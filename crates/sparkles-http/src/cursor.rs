//! Native query execution with bounded response backpressure, for a request that asks for
//! streaming and for an answer that automatic execution streams.
//!
//! Item 534 removes the thread-handoff gap in two ways:
//! 1. Pool-routed cursors (`execution=streaming`, and `execution=auto` when not running in
//!    place) open and serialize in one blocking-pool task instead of opening on the pool,
//!    returning to the handler, and waking a second pool task.
//! 2. In-place automatic cursors (`execution=auto` on a first run or quick cursor history)
//!    open and drain batches in place up to [`stream::STREAM_AFTER`], answering whole when
//!    the cursor ends first and handing the cursor and buffered bytes off to a blocking
//!    streaming producer otherwise. Explicit `execution=streaming` always stays on the
//!    blocking pool so client disconnect cancels it immediately.

use super::negotiation::Formats;
use super::*;
use axum::body::{Body, BodyDataStream};
use futures_util::Stream;
use sparkles::sparql::progress::{self, Progress};
use sparkles::sparql::results::{
    CursorWriteOptions, CursorWriter, LimitedWriter, OwnedNativeJsonMetadata, WriteStep,
};
use sparkles::sparql::{CursorPlan, CursorStats, CursorStatus, ExecutionMode, QueryExecution};
use sparkles_runtime::obs::DeferredReport;
use sparkles_runtime::state::running::Registration;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};
use std::time::Instant;

pub(super) struct Request {
    pub timeouts: stream::Timeouts,
    pub query: super::sparql::RequestText,
    pub options: QueryOptions,
    pub params: Params,
    pub uri: Uri,
    pub guard: Registration,
    pub limit: Option<u64>,
    /// the declared and runtime prefixes, for graph results (spec C20 §5)
    pub prefixes: std::collections::BTreeMap<String, String>,
    /// the I/O profile of the request (`profile=io`)
    pub io: Option<Arc<sparkles::ioacct::Profile>>,
}

/// Automatic-route request parameters shared by [`run_in_place`] and [`run_auto_pool`].
pub struct AutoRequest<'a> {
    pub timeouts: stream::Timeouts,
    pub query: String,
    pub options: QueryOptions,
    pub at: Option<sparkles::history::At>,
    pub params: &'a Params,
    pub uri: &'a Uri,
    pub guard: Registration,
    pub limit: Option<u64>,
    pub format: SolutionsFormat,
    pub thrift: bool,
    pub rdf_format: OutFormat,
    pub native_graph: bool,
    pub prefixes: std::collections::BTreeMap<String, String>,
    pub io: Option<Arc<sparkles::ioacct::Profile>>,
    pub quick_key: u64,
}

/// How an opened execution is answered: everything of [`Request`] except what opening
/// it needed.
pub(super) struct Serve {
    pub timeouts: stream::Timeouts,
    pub params: Params,
    pub uri: Uri,
    pub guard: Registration,
    pub limit: Option<u64>,
    fmt: ResolvedFormat,
    pub prefixes: std::collections::BTreeMap<String, String>,
    pub io: Option<Arc<sparkles::ioacct::Profile>>,
    pub timeout: Option<std::time::Duration>,
    inferences: read_receipt::Inferences,
    /// the read receipt the request asked for
    receipt: Option<read_receipt::Open>,
    /// the start of the query, for the phase spans (`None` when OTel is off)
    pub t0: Option<std::time::SystemTime>,
    /// The quick-query key of an answer that automatic execution chose to stream, and
    /// when its run began on the thread that planned it.
    pub quick: Option<(u64, Instant)>,
}

#[derive(Clone, Copy)]
struct ResolvedFormat {
    kind: QueryKind,
    writer: results::Format,
    content_type: &'static str,
    sparkles_error_plan: bool,
}

impl ResolvedFormat {
    fn new(kind: QueryKind, writer: results::Format) -> Self {
        Self {
            kind,
            writer,
            content_type: writer.media_type(),
            sparkles_error_plan: writer == results::Format::Solutions(SolutionsFormat::Sparkles),
        }
    }
}

struct OpenMeta {
    seq: u64,
    resolved: Option<sparkles::history::Resolved>,
    derived: Option<Arc<sparkles::sparql::reasoning::Applied>>,
    inferences: read_receipt::Inferences,
    algorithmic: bool,
    fmt: ResolvedFormat,
    receipt: Option<read_receipt::Open>,
    t0: Option<std::time::SystemTime>,
    quick_began: Instant,
}

struct OpenState {
    cursor: QueryExecution,
    seq: u64,
    fmt: ResolvedFormat,
    receipt: Option<read_receipt::Open>,
    /// whether the answer's spans include the cursor's operators
    keep_plan: bool,
    progress: Option<Arc<Progress>>,
}

/// How a cursor's answer ended: its statistics, and its final plan when the answer's
/// spans include its operators.
type Ended = (
    CursorStats,
    Option<CursorPlan>,
    Option<sparkles_runtime::geo::Work>,
);

/// The work of the spatial operators of `execution`, for the request's metrics.
fn execution_geo(execution: &QueryExecution) -> Option<sparkles_runtime::geo::Work> {
    match execution {
        QueryExecution::Select(c) => sparkles_runtime::geo::cursor_plan_work(c.plan()),
        QueryExecution::Graph(c) => sparkles_runtime::geo::cursor_plan_work(c.plan()),
        QueryExecution::Ask(r) | QueryExecution::Eager(r) => {
            sparkles_runtime::geo::plan_work(r.result().plan())
        }
    }
}

/// The plan of a cursor whose spans [`sparkles_runtime::otel::cursor_done`] writes, when
/// `keep` and the plan is shallow enough for its spans. A deeper plan has none.
fn span_plan(keep: bool, plan: &CursorPlan) -> Option<CursorPlan> {
    (keep && plan.depth() <= SPAN_PLAN_DEPTH).then(|| plan.clone())
}

/// The deepest cursor plan whose operators become spans.
const SPAN_PLAN_DEPTH: usize = 64;

/// [`span_plan`] for a cursor whose plan is still at hand when its spans are written.
fn spans_of(t0: Option<std::time::SystemTime>, plan: &CursorPlan) -> Option<&CursorPlan> {
    (sparkles_runtime::otel::wants_plan(t0) && plan.depth() <= SPAN_PLAN_DEPTH).then_some(plan)
}

struct SharedReportState {
    began: Instant,
    kind: QueryKind,
    t0: Option<std::time::SystemTime>,
    waits: stream::StreamControl,
    /// The progress of a watched query, which ends as its response does.
    progress: Option<Arc<Progress>>,
}

/// Make the way an answer failed the outcome of a watched query. The cursor may have seen
/// another one: it ended before the response went over its limit, or the query was an ASK,
/// which ends before its answer is written. Without a cause of its own, a failure of an
/// answer that nobody reads is its reader's.
fn conclude(progress: Option<&Arc<Progress>>, error: &Error, unread: bool) {
    let Some(progress) = progress else { return };
    progress.conclude(match progress::Outcome::of(error) {
        progress::Outcome::Error if unread => progress::Outcome::Cancelled,
        outcome => outcome,
    });
}

/// A watched query whose answer has no format that the request accepts.
fn conclude_unwritten(options: &QueryOptions) {
    if let Some(progress) = &options.progress {
        progress.conclude(progress::Outcome::Error);
    }
}

#[allow(clippy::too_many_arguments)]
fn write_cursor_execution(
    cursor: &mut QueryExecution,
    writer: &mut LimitedWriter<stream::SwitchWriter>,
    seq: u64,
    dataset_id: &str,
    io: Option<&sparkles::ioacct::Profile>,
    receipt: Option<&read_receipt::Open>,
    send: Option<usize>,
    prefix_map: &std::collections::BTreeMap<String, String>,
    prefixes: &[(String, String)],
    fmt: &ResolvedFormat,
    direct: Option<jsonld::Direct>,
    sent_slot: &parking_lot::Mutex<Option<u64>>,
    plan_slot: &parking_lot::Mutex<Option<serde_json::Value>>,
    stats_slot: &parking_lot::Mutex<Option<Ended>>,
    keep_plan: bool,
    progress: Option<&Arc<Progress>>,
) -> sparkles::Result<()> {
    let read_receipt = receipt.map(|open| &**open.receipt());
    let metadata = Some(results::NativeJsonMetadata {
        commit: seq,
        dataset_id,
        io,
        read_receipt,
    });
    let result = match cursor {
        QueryExecution::Graph(cursor)
            if matches!(fmt.writer, results::Format::Rdf(RdfFormat::JsonLd { .. }))
                && let Some(direct) = direct =>
        {
            let mut sent = 0u64;
            let written = direct.run(
                cursor.cancellation_token(),
                cursor.deadline(),
                None,
                Some(cursor.output_budget()),
                |push| {
                    let budget = cursor.output_budget();
                    // Reserve the same serializer workspace as the ordinary RDF writer.
                    let _workspace = budget.reserve(
                        (128 << 10)
                            + prefixes
                                .iter()
                                .map(|(p, iri)| (p.len() + iri.len()) as u64 * 4 + 128)
                                .sum::<u64>(),
                    )?;
                    while let Some(batch) = cursor.next_batch()? {
                        for quad in batch.quads() {
                            if sent.is_multiple_of(1024) {
                                budget.check()?;
                            }
                            push(quad)?;
                            sent += 1;
                        }
                    }
                    Ok(())
                },
            );
            *sent_slot.lock() = Some(sent);
            written
        }
        QueryExecution::Eager(result) => {
            let sent = results::RowCount::with_ledger(writer.get_ref().ledger());
            let written = serialize_result(
                result.result(),
                writer,
                fmt.writer,
                send,
                prefix_map,
                seq,
                dataset_id,
                io,
                read_receipt,
                &sent,
            );
            *sent_slot.lock() = Some(sent.get());
            written
        }
        QueryExecution::Select(cursor) => {
            let sent = results::RowCount::with_ledger(writer.get_ref().ledger());
            let options = results::WriteOptions {
                send,
                metadata,
                ..results::WriteOptions::new(fmt.writer, &sent)
            };
            let written = results::write(results::Source::Select(cursor), options, &mut *writer);
            *sent_slot.lock() = Some(sent.get());
            written.map(|_| ())
        }
        QueryExecution::Graph(cursor) => {
            let sent = results::RowCount::with_ledger(writer.get_ref().ledger());
            // Only native graph documents can mark a truncated result.
            let options = results::WriteOptions {
                send: send.filter(|_| fmt.sparkles_error_plan),
                prefixes,
                metadata,
                ..results::WriteOptions::new(fmt.writer, &sent)
            };
            let written = results::write(results::Source::Graph(cursor), options, &mut *writer);
            *sent_slot.lock() = Some(sent.get());
            written.map(|_| ())
        }
        QueryExecution::Ask(result) => {
            let rows = results::RowCount::new();
            let options = results::WriteOptions {
                send,
                metadata,
                ..results::WriteOptions::new(fmt.writer, &rows)
            };
            results::write(results::Source::Result(result.result()), options, writer).map(drop)
        }
    }
    .map_err(|e| writer.classify(e));
    if let Err(error) = &result {
        // now, since the end of the answer may be read before its producer reports it
        let unread = cursor.cancellation_token().load(Ordering::Relaxed);
        conclude(progress, error, unread);
    }
    if result.is_err() && fmt.sparkles_error_plan {
        // a cursor's plan serializes on stack segments it grows per level, and the
        // response writer sizes the stack for writing and dropping the value
        *plan_slot.lock() = match &*cursor {
            QueryExecution::Select(c) => serde_json::to_value(c.plan()).ok(),
            QueryExecution::Graph(c) => serde_json::to_value(c.plan()).ok(),
            _ => None,
        };
    }
    let plan = match &*cursor {
        QueryExecution::Select(c) => span_plan(keep_plan, c.plan()),
        QueryExecution::Graph(c) => span_plan(keep_plan, c.plan()),
        _ => None,
    };
    *stats_slot.lock() = Some((cursor.stats(), plan, execution_geo(cursor)));
    result
}

fn finish_stream_end(
    end: stream::StreamEnd,
    ended: Option<Ended>,
    sent_rows: Option<u64>,
    ended_slot: &parking_lot::Mutex<Option<CursorStats>>,
    final_report: &DeferredReport,
    shared: &SharedReportState,
) {
    let (stats, plan, geo_work) = match ended {
        Some((stats, plan, geo)) => (Some(stats), plan, geo),
        None => (None, None, None),
    };
    ended_slot.lock().clone_from(&stats);
    if let Some(error) = &end.error {
        conclude(shared.progress.as_ref(), error, end.disconnected);
    }
    let wait_ms = shared.waits.wait_ms();
    let exec_ms = stats.as_ref().map_or(0.0, |s| s.timing.exec_ms);
    let serialize_ms = (shared.began.elapsed().as_secs_f64() * 1000.0 - exec_ms - wait_ms).max(0.0);
    let (outcome, budget) = end.outcome();
    let rows = end.reported_rows(sent_rows, stats.as_ref().map(|s| s.emitted_rows));
    if let Some(stats) = &stats {
        sparkles_runtime::otel::cursor_done(
            shared.t0,
            shared.kind,
            stats,
            plan.as_ref(),
            serialize_ms,
        );
    }
    let mut timing = stats.as_ref().map(|s| s.timing.clone());
    if let Some(t) = &mut timing {
        t.serialize_ms = serialize_ms;
    }
    final_report.producer_done(RequestReport {
        operation: Some(Op::Query),
        outcome,
        budget,
        rows,
        timing,
        serialize_ms: Some(serialize_ms),
        response_bytes: Some(end.bytes),
        mem_peak_bytes: stats.as_ref().map(|s| s.mem_peak_bytes),
        rows_produced: stats.as_ref().map(|s| s.rows_produced),
        cursor_status: stats.as_ref().map(|s| s.status),
        transport_wait_ms: Some(wait_ms),
        geo_work,
        ..Default::default()
    });
}

#[allow(clippy::too_many_arguments)]
fn build_cursor_headers(
    ds: &Arc<Dataset>,
    params: &Params,
    uri: &Uri,
    inferences: &read_receipt::Inferences,
    seq: u64,
    resolved: Option<&sparkles::history::Resolved>,
    derived: Option<&sparkles::sparql::reasoning::Applied>,
    content_type: &'static str,
    describe_truncated: bool,
    receipt: Option<header::HeaderValue>,
    body: Body,
) -> axum::response::Response {
    let ct = if params.has("force-accept") {
        "text/plain; charset=utf-8"
    } else {
        content_type
    };
    let mut response = with_commit(
        ([(header::CONTENT_TYPE, ct)], body).into_response(),
        ds,
        seq,
    );
    // a DESCRIBE that stopped at its limit, as the eager route reports it; a streamed
    // answer's headers go out before the cursor knows
    if describe_truncated {
        response.headers_mut().insert(
            describe::SPARKLES_DESCRIBE_TRUNCATED,
            header::HeaderValue::from_static("true"),
        );
    }
    if let Some(receipt) = receipt {
        response
            .headers_mut()
            .insert(read_receipt::SPARKLES_READ_RECEIPT, receipt);
    }
    if let Some(value) = inferences.header() {
        response
            .headers_mut()
            .insert(sparkles_runtime::reasoning::SPARKLES_INFERENCES, value);
    }
    with_reasoning(history::history_headers(response, resolved, uri), derived)
}

#[allow(clippy::too_many_arguments)]
fn finish_serialized_response(
    ds: &Arc<Dataset>,
    params: &Params,
    uri: &Uri,
    mut guard: Registration,
    timeout: Option<std::time::Duration>,
    meta: OpenMeta,
    quick: Option<(u64, Instant)>,
    serialized: ApiResult<stream::Serialized>,
    ended: &parking_lot::Mutex<Option<CursorStats>>,
    failed_plan: &parking_lot::Mutex<Option<serde_json::Value>>,
    deferred: DeferredReport,
) -> ApiResult {
    let serialized = match serialized {
        Ok(serialized) => serialized,
        Err(error) => {
            if let Some((key, _)) = quick {
                QUICK.record(key, f64::INFINITY);
            }
            let mut error = with_timeout(error, timeout);
            if let (Some(plan), Some(body)) = (failed_plan.lock().take(), error.1.as_object_mut()) {
                body.insert("plan".into(), plan);
                body.insert("commit".into(), meta.seq.into());
            }
            let mut response = error.into_response();
            response.extensions_mut().insert(deferred);
            return Ok(response);
        }
    };
    let abort = serialized.abort_handle();
    let mut describe_truncated = false;
    let receipt = meta.receipt.as_ref().and_then(|open| match &serialized {
        stream::Serialized::Whole { .. } => open.header(ended.lock().as_ref()),
        _ => open.header(None),
    });
    let body = match serialized {
        // An automatic answer whose whole body is known is sent with its length, as an
        // eager one is, and has no query left to cancel.
        stream::Serialized::Whole { body, .. } if quick.is_some() => {
            describe_truncated = ended.lock().as_ref().is_some_and(|s| s.describe_truncated);
            record_whole(quick, &meta, ended);
            drop(guard);
            Body::from(body)
        }
        stream::Serialized::Whole { body, .. } => {
            describe_truncated = ended.lock().as_ref().is_some_and(|s| s.describe_truncated);
            Body::from_stream(CancelBody::new(guard, Body::from(body).into_data_stream()))
        }
        stream::Serialized::Streamed(body) | stream::Serialized::Timed { body, .. } => {
            if let Some((key, _)) = quick {
                QUICK.record(key, f64::INFINITY);
            }
            if let Some(abort) = &abort {
                guard.end_on(abort);
            }
            Body::from_stream(CancelBody::new(guard, body.into_data_stream()))
        }
    };
    let mut response = build_cursor_headers(
        ds,
        params,
        uri,
        &meta.inferences,
        meta.seq,
        meta.resolved.as_ref(),
        meta.derived.as_deref(),
        meta.fmt.content_type,
        describe_truncated,
        receipt,
        body,
    );
    response.extensions_mut().insert(deferred);
    if let Some(abort) = abort {
        response.extensions_mut().insert(abort);
    }
    Ok(response)
}

/// Remember how long an automatic query whose whole body is known took, unless it called
/// an algorithm or did not complete.
fn record_whole(
    quick: Option<(u64, Instant)>,
    meta: &OpenMeta,
    ended: &parking_lot::Mutex<Option<CursorStats>>,
) {
    if let Some((key, began)) = quick {
        if meta.algorithmic {
            QUICK.record(key, f64::INFINITY);
        } else if ended.lock().as_ref().map(|s| s.status) == Some(CursorStatus::Complete) {
            let ms = began.elapsed().as_secs_f64() * 1000.0;
            QUICK.record(key, ms);
        }
    }
}

/// Whether the text of a query has the keyword DESCRIBE, in any case, which every
/// DESCRIBE query has.
fn names_describe(query: &str) -> bool {
    query
        .as_bytes()
        .windows(8)
        .any(|w| w.eq_ignore_ascii_case(b"describe"))
}

/// Explicit `execution=streaming`: opens and writes the cursor in one blocking-pool task
/// so client disconnect cancels it while avoiding the two middle thread hops (item 534).
pub(super) async fn run(ds: Arc<Dataset>, request: Request, formats: Formats) -> ApiResult {
    #[cfg(test)]
    route_stats::note_pool_streaming();
    let Request {
        timeouts,
        query,
        options,
        params,
        uri,
        mut guard,
        limit,
        prefixes: prefix_map,
        io,
    } = request;
    let at = history::at_param(&params)?;
    let timeout = options.timeout;
    let revision = read_receipt::revision(&ds, &options);
    let wants_receipt = read_receipt::wanted(&params);
    let send = params.get("send").and_then(|s| s.parse::<usize>().ok());
    let t0 = sparkles_runtime::otel::start();
    let prefixes = prefix_map
        .iter()
        .map(|(a, b)| (a.clone(), b.clone()))
        .collect::<Vec<_>>();
    let dataset_id = ds.store.dataset_id().to_string();

    let completed: Arc<parking_lot::Mutex<Option<Ended>>> = Default::default();
    let stats_slot = completed.clone();
    let ended: Arc<parking_lot::Mutex<Option<CursorStats>>> = Default::default();
    let ended_slot = ended.clone();
    let failed_plan: Arc<parking_lot::Mutex<Option<serde_json::Value>>> = Default::default();
    let plan_slot = failed_plan.clone();
    let sent_rows: Arc<parking_lot::Mutex<Option<u64>>> = Default::default();
    let sent_slot = sent_rows.clone();
    let report_state: Arc<parking_lot::Mutex<Option<SharedReportState>>> = Default::default();
    let report_state_open = report_state.clone();
    let deferred = DeferredReport::default();
    let final_report = deferred.clone();

    // A DESCRIBE that may stop at its limit of triples buffers its first bytes as an
    // automatic answer does, so that a description that ends within the buffer carries
    // `Sparkles-Describe-Truncated` as the eager answer does.
    let early = !(options.describe.max_triples.is_some() && names_describe(&query));
    let open_ds = ds.clone();
    let direct = jsonld::Direct::for_query(&params, &options, limit);
    let opening = stream::open_and_serialize_controlled::<OpenMeta, OpenState, _, _, _>(
        limit,
        early,
        timeouts,
        move || {
            let quick_began = Instant::now();
            let (snapshot, resolved) = history::snapshot_for(&open_ds, at.as_ref(), &options)?;
            #[cfg(all(test, feature = "reasoning"))]
            crate::router_tests::reasoning::change_on_read(&open_ds, false);
            let seq = snapshot.commit;
            let cursor = super::sparql::parse_cache::query_execution_cached(
                snapshot,
                &query,
                &options,
                &Default::default(),
                ExecutionMode::Streaming,
            )?;
            let derived = cursor.reasoning();
            #[cfg(all(test, feature = "reasoning"))]
            crate::router_tests::reasoning::change_on_read(&open_ds, true);
            let read = read_receipt::Read {
                ds: &open_ds,
                query: &query,
                opts: &options,
                execution: cursor.reading(),
                commit: seq,
                historical: resolved.as_ref().is_some_and(|r| r.historical),
                applied: derived.as_deref(),
                revision,
            };
            let sources = read.sources(wants_receipt);
            let inferences = read.inferences(sources, wants_receipt);
            let algorithmic = cursor.uses_algorithms();
            let kind = cursor.kind();
            let fmt = ResolvedFormat::new(
                kind,
                formats
                    .check(kind)
                    .inspect_err(|_| conclude_unwritten(&options))?,
            );
            let receipt = wants_receipt.then(|| {
                read.receipt(
                    sources,
                    &inferences,
                    kind,
                    fmt.sparkles_error_plan,
                    send,
                    limit,
                )
            });
            let control = stream::StreamControl::new(
                cursor.cancellation_token(),
                cursor.deadline(),
                cursor.deadline_pause(),
                timeout,
            );
            let began = Instant::now();
            *report_state_open.lock() = Some(SharedReportState {
                began,
                kind,
                t0,
                waits: control.clone(),
                progress: options.progress.clone(),
            });
            Ok(stream::Opened {
                meta: OpenMeta {
                    seq,
                    resolved,
                    derived,
                    inferences,
                    algorithmic,
                    fmt,
                    receipt: receipt.clone(),
                    t0,
                    quick_began,
                },
                control,
                state: OpenState {
                    cursor,
                    seq,
                    fmt,
                    receipt,
                    keep_plan: sparkles_runtime::otel::wants_plan(t0),
                    progress: options.progress.clone(),
                },
            })
        },
        move |mut state, writer| {
            write_cursor_execution(
                &mut state.cursor,
                writer,
                state.seq,
                &dataset_id,
                io.as_deref(),
                state.receipt.as_ref(),
                send,
                &prefix_map,
                &prefixes,
                &state.fmt,
                direct,
                &sent_slot,
                &plan_slot,
                &stats_slot,
                state.keep_plan,
                state.progress.as_ref(),
            )
        },
        move |end| {
            let shared = report_state
                .lock()
                .take()
                .expect("report state set on cursor open");
            finish_stream_end(
                end,
                completed.lock().take(),
                *sent_rows.lock(),
                &ended_slot,
                &final_report,
                &shared,
            );
        },
    );
    let opened = guard
        .waiting(opening)
        .await
        .map_err(|e| with_timeout(e, timeout))?;

    let stream::OpenedSerialized { meta, serialized } = opened;
    finish_serialized_response(
        &ds,
        &params,
        &uri,
        guard,
        timeout,
        meta,
        None,
        serialized,
        &ended,
        &failed_plan,
        deferred,
    )
}

/// Pool route for `execution=auto` when not running in place: opens the query's cursor and
/// writes its body in the same blocking-pool task (item 534).
pub(super) async fn run_auto_pool(
    ds: Arc<Dataset>,
    req: AutoRequest<'_>,
    formats: Formats,
    body: axum::body::Bytes,
) -> ApiResult<axum::response::Response> {
    let AutoRequest {
        timeouts,
        query,
        options,
        at,
        params,
        uri,
        mut guard,
        limit,
        format,
        thrift: _,
        rdf_format: _,
        native_graph: _,
        prefixes: prefix_map,
        io,
        quick_key,
    } = req;
    let timeout = options.timeout;
    let revision = read_receipt::revision(&ds, &options);
    let wants_receipt = read_receipt::wanted(params);
    let send = params.get("send").and_then(|s| s.parse::<usize>().ok());
    let failed_plan_flag = format == SolutionsFormat::Sparkles;
    let prefixes = prefix_map
        .iter()
        .map(|(a, b)| (a.clone(), b.clone()))
        .collect::<Vec<_>>();
    let dataset_id = ds.store.dataset_id().to_string();

    let completed: Arc<parking_lot::Mutex<Option<Ended>>> = Default::default();
    let stats_slot = completed.clone();
    let ended: Arc<parking_lot::Mutex<Option<CursorStats>>> = Default::default();
    let ended_slot = ended.clone();
    let failed_plan: Arc<parking_lot::Mutex<Option<serde_json::Value>>> = Default::default();
    let plan_slot = failed_plan.clone();
    let sent_rows: Arc<parking_lot::Mutex<Option<u64>>> = Default::default();
    let sent_slot = sent_rows.clone();
    let report_state: Arc<parking_lot::Mutex<Option<SharedReportState>>> = Default::default();
    let report_state_open = report_state.clone();
    let deferred = DeferredReport::default();
    let final_report = deferred.clone();

    let open_ds = ds.clone();
    let direct = jsonld::Direct::for_query(params, &options, limit);
    let opening = stream::open_and_serialize_controlled(
        limit,
        /* early */ false,
        timeouts,
        move || {
            let _decoded_body = body;
            let t = Instant::now();
            let t0 = sparkles_runtime::otel::start();
            let (snap, resolved) = history::snapshot_for(&open_ds, at.as_ref(), &options)?;
            #[cfg(all(test, feature = "reasoning"))]
            crate::router_tests::reasoning::change_on_read(&open_ds, false);
            let seq = snap.commit;
            let cursor = match super::sparql::parse_cache::query_execution_with_plan_cached(
                snap,
                &query,
                &options,
                &Default::default(),
                ExecutionMode::Auto,
            ) {
                Ok(cursor) => cursor,
                Err(f) => return Err(query_failure_error(f, failed_plan_flag, seq)),
            };
            #[cfg(test)]
            route_stats::note_pool_auto(quick_key);
            let derived = cursor.reasoning();
            #[cfg(all(test, feature = "reasoning"))]
            crate::router_tests::reasoning::change_on_read(&open_ds, true);
            let read = read_receipt::Read {
                ds: &open_ds,
                query: &query,
                opts: &options,
                execution: cursor.reading(),
                commit: seq,
                historical: resolved.as_ref().is_some_and(|r| r.historical),
                applied: derived.as_deref(),
                revision,
            };
            let sources = read.sources(wants_receipt);
            let inferences = read.inferences(sources, wants_receipt);
            let algorithmic = cursor.uses_algorithms();
            let kind = cursor.kind();
            let fmt = ResolvedFormat::new(
                kind,
                formats
                    .check(kind)
                    .inspect_err(|_| conclude_unwritten(&options))?,
            );
            let receipt = wants_receipt.then(|| {
                read.receipt(
                    sources,
                    &inferences,
                    kind,
                    fmt.sparkles_error_plan,
                    send,
                    limit,
                )
            });
            let control = stream::StreamControl::new(
                cursor.cancellation_token(),
                cursor.deadline(),
                cursor.deadline_pause(),
                timeout,
            );
            let began = Instant::now();
            *report_state_open.lock() = Some(SharedReportState {
                began,
                kind,
                t0,
                waits: control.clone(),
                progress: options.progress.clone(),
            });
            Ok(stream::Opened {
                meta: OpenMeta {
                    seq,
                    resolved,
                    derived,
                    inferences,
                    algorithmic,
                    fmt,
                    receipt: receipt.clone(),
                    t0,
                    quick_began: t,
                },
                control,
                state: OpenState {
                    cursor,
                    seq,
                    fmt,
                    receipt,
                    keep_plan: sparkles_runtime::otel::wants_plan(t0),
                    progress: options.progress.clone(),
                },
            })
        },
        move |mut state, writer| {
            write_cursor_execution(
                &mut state.cursor,
                writer,
                state.seq,
                &dataset_id,
                io.as_deref(),
                state.receipt.as_ref(),
                send,
                &prefix_map,
                &prefixes,
                &state.fmt,
                direct,
                &sent_slot,
                &plan_slot,
                &stats_slot,
                state.keep_plan,
                state.progress.as_ref(),
            )
        },
        move |end| {
            let shared = report_state
                .lock()
                .take()
                .expect("report state set on cursor open");
            finish_stream_end(
                end,
                completed.lock().take(),
                *sent_rows.lock(),
                &ended_slot,
                &final_report,
                &shared,
            );
        },
    );
    let opened = guard.waiting(opening).await;

    let opened = match opened {
        Ok(opened) => opened,
        Err(e) => {
            QUICK.record(quick_key, f64::INFINITY);
            return Err(with_timeout(e, timeout));
        }
    };
    let stream::OpenedSerialized { meta, serialized } = opened;
    let quick = Some((quick_key, meta.quick_began));
    finish_serialized_response(
        &ds,
        params,
        uri,
        guard,
        timeout,
        meta,
        quick,
        serialized,
        &ended,
        &failed_plan,
        deferred,
    )
}

#[allow(clippy::large_enum_variant)]
enum InPlaceWork {
    OpenErr(ApiError),
    CursorWhole {
        body: axum::body::Bytes,
        bytes: u64,
        meta: OpenMeta,
        stats: CursorStats,
        serialize_ms: f64,
        geo: Option<sparkles_runtime::geo::Work>,
    },
    CursorFailed {
        error: Error,
        plan: Option<serde_json::Value>,
        bytes: u64,
        meta: OpenMeta,
        stats: Option<CursorStats>,
        serialize_ms: f64,
        geo: Option<sparkles_runtime::geo::Work>,
    },
    CursorHandoff {
        writer: CursorWriter<LimitedWriter<stream::SwitchWriter>>,
        w: LimitedWriter<stream::SwitchWriter>,
        control: stream::StreamControl,
        meta: OpenMeta,
        began: Instant,
    },
    /// Only used if an `ASK` native JSON document (e.g. gigantic EXPLAIN plan) exceeds
    /// `STREAM_AFTER` bytes; `AskResult` is repeatable so it falls back to `serve`.
    CursorFallback {
        cursor: Box<QueryExecution>,
        meta: OpenMeta,
    },
}

/// In-place route for `execution=auto` when eligible (first run or quick cursor/ASK
/// history): opens and drains the cursor in place up to [`stream::STREAM_AFTER`] bytes,
/// returning a whole response with zero thread hops when it finishes under the threshold,
/// or handing off the cursor and buffered bytes to a blocking streaming task otherwise
/// (item 534).
pub(super) async fn run_in_place(
    ds: Arc<Dataset>,
    req: AutoRequest<'_>,
    formats: Formats,
) -> ApiResult<axum::response::Response> {
    run_in_place_mode(ds, req, ExecutionMode::Auto, Some(formats)).await
}

#[cfg(test)]
pub async fn run_in_place_with_mode(
    ds: Arc<Dataset>,
    req: AutoRequest<'_>,
    mode: ExecutionMode,
) -> ApiResult<axum::response::Response> {
    run_in_place_mode(ds, req, mode, None).await
}

async fn run_in_place_mode(
    ds: Arc<Dataset>,
    req: AutoRequest<'_>,
    mode: ExecutionMode,
    formats: Option<Formats>,
) -> ApiResult<axum::response::Response> {
    let AutoRequest {
        timeouts,
        query,
        options,
        at,
        params,
        uri,
        guard,
        limit,
        format,
        thrift,
        rdf_format,
        native_graph,
        prefixes: prefix_map,
        io,
        quick_key,
        ..
    } = req;
    let timeout = options.timeout;
    let revision = read_receipt::revision(&ds, &options);
    let wants_receipt = read_receipt::wanted(params);
    let send = params.get("send").and_then(|s| s.parse::<usize>().ok());
    let failed_plan_flag = format == SolutionsFormat::Sparkles;
    let dataset_id = ds.store.dataset_id().to_string();
    #[cfg(test)]
    let threshold = {
        let probe = super::algo::probe::current();
        if probe.producer.is_some() || probe.queued_producer.is_some() {
            1
        } else {
            stream::STREAM_AFTER
        }
    };
    #[cfg(not(test))]
    let threshold = stream::STREAM_AFTER;

    let run_ds = ds.clone();
    let run_prefixes = prefix_map.clone();
    let run_io = io.clone();
    let work = inline::run(move || -> InPlaceWork {
        let t = Instant::now();
        let t0 = sparkles_runtime::otel::start();
        let (snap, resolved) = match history::snapshot_for(&run_ds, at.as_ref(), &options) {
            Ok(v) => v,
            Err(e) => return InPlaceWork::OpenErr(e.into()),
        };
        #[cfg(all(test, feature = "reasoning"))]
        crate::router_tests::reasoning::change_on_read(&run_ds, false);
        let seq = snap.commit;
        let execution = match super::sparql::parse_cache::query_execution_with_plan_cached(
            snap,
            &query,
            &options,
            &Default::default(),
            mode,
        ) {
            Ok(exec) => exec,
            Err(f) => return InPlaceWork::OpenErr(query_failure_error(f, failed_plan_flag, seq)),
        };
        let derived = execution.reasoning();
        #[cfg(all(test, feature = "reasoning"))]
        crate::router_tests::reasoning::change_on_read(&run_ds, true);
        let read = read_receipt::Read {
            ds: &run_ds,
            query: &query,
            opts: &options,
            execution: execution.reading(),
            commit: seq,
            historical: resolved.as_ref().is_some_and(|r| r.historical),
            applied: derived.as_deref(),
            revision,
        };
        let sources = read.sources(wants_receipt);
        let inferences = read.inferences(sources, wants_receipt);
        let algorithmic = execution.uses_algorithms();
        let kind = execution.kind();
        let selected = match formats {
            Some(formats) => match formats.check(kind) {
                Ok(writer) => writer,
                Err(e) => return InPlaceWork::OpenErr(e),
            },
            // The direct execution test harness supplies writers without HTTP headers.
            None => match kind {
                QueryKind::Select if thrift => results::Format::ResultsThrift,
                QueryKind::Select | QueryKind::Ask => results::Format::Solutions(format),
                _ if native_graph => results::Format::Solutions(SolutionsFormat::Sparkles),
                _ => rdf_format.format(),
            },
        };
        let fmt = ResolvedFormat::new(kind, selected);
        let receipt = wants_receipt.then(|| {
            read.receipt(
                sources,
                &inferences,
                kind,
                fmt.sparkles_error_plan,
                send,
                limit,
            )
        });
        let read_receipt = receipt.as_ref().map(|open| open.receipt().clone());
        let control = stream::StreamControl::new(
            execution.cancellation_token(),
            execution.deadline(),
            execution.deadline_pause(),
            timeout,
        );
        let meta = OpenMeta {
            seq,
            resolved,
            derived,
            inferences,
            algorithmic,
            fmt,
            receipt,
            t0,
            quick_began: t,
        };
        let began = Instant::now();
        match execution {
            QueryExecution::Eager(_) => unreachable!(),
            QueryExecution::Ask(result) => {
                // Bounded trial: stop before buffering past `threshold` so oversized ASK
                // documents (e.g. large EXPLAIN plans) fall back without buffering twice.
                let sw = stream::SwitchWriter::new_in_place_trial(threshold, control.clone());
                let mut w = LimitedWriter::new(sw, limit, None);
                let metadata = Some(results::NativeJsonMetadata {
                    commit: seq,
                    dataset_id: &dataset_id,
                    io: run_io.as_deref(),
                    read_receipt: read_receipt.as_deref(),
                });
                let rows = results::RowCount::new();
                let options = results::WriteOptions {
                    send,
                    metadata,
                    ..results::WriteOptions::new(meta.fmt.writer, &rows)
                };
                let written =
                    results::write(results::Source::Result(result.result()), options, &mut w)
                        .map(drop)
                        .map_err(|e| control.classify(w.classify(e)));
                let exec_stats = QueryExecution::Ask(result);
                if w.get_ref().deferred() {
                    return InPlaceWork::CursorFallback {
                        cursor: Box::new(exec_stats),
                        meta,
                    };
                }
                let stats = exec_stats.stats();
                let serialize_ms =
                    (began.elapsed().as_secs_f64() * 1000.0 - stats.timing.exec_ms).max(0.0);
                match written {
                    Ok(()) if w.written() <= threshold as u64 => {
                        let bytes = w.written();
                        let body = w.into_inner().into_whole_body();
                        if let QueryExecution::Ask(answer) = &exec_stats {
                            sparkles_runtime::otel::query_done(t0, answer.result(), serialize_ms);
                        }
                        InPlaceWork::CursorWhole {
                            body,
                            bytes,
                            meta,
                            stats,
                            serialize_ms,
                            geo: execution_geo(&exec_stats),
                        }
                    }
                    Ok(()) => InPlaceWork::CursorFallback {
                        cursor: Box::new(exec_stats),
                        meta,
                    },
                    Err(error) => {
                        if let QueryExecution::Ask(answer) = &exec_stats {
                            sparkles_runtime::otel::query_done(t0, answer.result(), serialize_ms);
                        }
                        InPlaceWork::CursorFailed {
                            error,
                            plan: None,
                            bytes: w.written(),
                            meta,
                            stats: Some(stats),
                            serialize_ms,
                            geo: execution_geo(&exec_stats),
                        }
                    }
                }
            }
            QueryExecution::Select(cursor) => {
                let sw = stream::SwitchWriter::new_in_place_cursor(threshold, control.clone());
                let ledger = sw.ledger();
                let mut w_slot = Some(LimitedWriter::new(sw, limit, None));
                let metadata = meta
                    .fmt
                    .sparkles_error_plan
                    .then(|| OwnedNativeJsonMetadata {
                        commit: seq,
                        dataset_id,
                        io: run_io,
                        read_receipt,
                    });
                let opts = CursorWriteOptions {
                    format: meta.fmt.writer,
                    send,
                    prefixes: Vec::new(),
                    metadata,
                    ledger: Some(ledger),
                };
                let mut cursor_writer = CursorWriter::select(*cursor, opts);
                let step = cursor_writer.write_until(&mut w_slot, threshold as u64);
                let w = w_slot.expect("in-place writer preserved");
                match step {
                    Ok(WriteStep::Done(stats)) if w.written() <= threshold as u64 => {
                        let bytes = w.written();
                        let body = w.into_inner().into_whole_body();
                        let serialize_ms = (began.elapsed().as_secs_f64() * 1000.0
                            - stats.timing.exec_ms)
                            .max(0.0);
                        sparkles_runtime::otel::cursor_done(
                            t0,
                            meta.fmt.kind,
                            &stats,
                            spans_of(t0, cursor_writer.plan()),
                            serialize_ms,
                        );
                        InPlaceWork::CursorWhole {
                            body,
                            bytes,
                            meta,
                            stats,
                            serialize_ms,
                            geo: sparkles_runtime::geo::cursor_plan_work(cursor_writer.plan()),
                        }
                    }
                    Ok(WriteStep::Paused) | Ok(WriteStep::Done(_)) => InPlaceWork::CursorHandoff {
                        writer: cursor_writer,
                        w,
                        control,
                        meta,
                        began,
                    },
                    Err(e) => {
                        let error = control.classify(w.classify(e));
                        let plan = if meta.fmt.sparkles_error_plan {
                            cursor_writer.plan_value()
                        } else {
                            None
                        };
                        let stats = cursor_writer.stats();
                        let serialize_ms = (began.elapsed().as_secs_f64() * 1000.0
                            - stats.timing.exec_ms)
                            .max(0.0);
                        sparkles_runtime::otel::cursor_done(
                            t0,
                            meta.fmt.kind,
                            &stats,
                            spans_of(t0, cursor_writer.plan()),
                            serialize_ms,
                        );
                        InPlaceWork::CursorFailed {
                            error,
                            plan,
                            bytes: w.written(),
                            meta,
                            stats: Some(stats),
                            serialize_ms,
                            geo: sparkles_runtime::geo::cursor_plan_work(cursor_writer.plan()),
                        }
                    }
                }
            }
            QueryExecution::Graph(cursor) => {
                let sw = stream::SwitchWriter::new_in_place_cursor(threshold, control.clone());
                let ledger = sw.ledger();
                let mut w_slot = Some(LimitedWriter::new(sw, limit, None));
                let native_graph = meta.fmt.sparkles_error_plan;
                let metadata = native_graph.then(|| OwnedNativeJsonMetadata {
                    commit: seq,
                    dataset_id,
                    io: run_io,
                    read_receipt,
                });
                let prefixes = run_prefixes.into_iter().collect::<Vec<(String, String)>>();
                let opts = CursorWriteOptions {
                    format: meta.fmt.writer,
                    send: send.filter(|_| native_graph),
                    prefixes,
                    metadata,
                    ledger: Some(ledger),
                };
                let mut cursor_writer = CursorWriter::graph(*cursor, opts);
                let step = cursor_writer.write_until(&mut w_slot, threshold as u64);
                let w = w_slot.expect("in-place writer preserved");
                match step {
                    Ok(WriteStep::Done(stats)) if w.written() <= threshold as u64 => {
                        let bytes = w.written();
                        let body = w.into_inner().into_whole_body();
                        let serialize_ms = (began.elapsed().as_secs_f64() * 1000.0
                            - stats.timing.exec_ms)
                            .max(0.0);
                        sparkles_runtime::otel::cursor_done(
                            t0,
                            meta.fmt.kind,
                            &stats,
                            spans_of(t0, cursor_writer.plan()),
                            serialize_ms,
                        );
                        InPlaceWork::CursorWhole {
                            body,
                            bytes,
                            meta,
                            stats,
                            serialize_ms,
                            geo: sparkles_runtime::geo::cursor_plan_work(cursor_writer.plan()),
                        }
                    }
                    Ok(WriteStep::Paused) | Ok(WriteStep::Done(_)) => InPlaceWork::CursorHandoff {
                        writer: cursor_writer,
                        w,
                        control,
                        meta,
                        began,
                    },
                    Err(e) => {
                        let error = control.classify(w.classify(e));
                        let plan = if meta.fmt.sparkles_error_plan {
                            cursor_writer.plan_value()
                        } else {
                            None
                        };
                        let stats = cursor_writer.stats();
                        let serialize_ms = (began.elapsed().as_secs_f64() * 1000.0
                            - stats.timing.exec_ms)
                            .max(0.0);
                        sparkles_runtime::otel::cursor_done(
                            t0,
                            meta.fmt.kind,
                            &stats,
                            spans_of(t0, cursor_writer.plan()),
                            serialize_ms,
                        );
                        InPlaceWork::CursorFailed {
                            error,
                            plan,
                            bytes: w.written(),
                            meta,
                            stats: Some(stats),
                            serialize_ms,
                            geo: sparkles_runtime::geo::cursor_plan_work(cursor_writer.plan()),
                        }
                    }
                }
            }
        }
    });

    let work = match work {
        Ok(work) => work,
        Err(panic_err) => {
            QUICK.record(quick_key, f64::INFINITY);
            return Err(panic_err);
        }
    };
    match work {
        InPlaceWork::OpenErr(e) => {
            QUICK.record(quick_key, f64::INFINITY);
            Err(with_timeout(e, timeout))
        }
        InPlaceWork::CursorWhole {
            body,
            bytes,
            meta,
            stats,
            serialize_ms,
            geo,
        } => {
            #[cfg(test)]
            route_stats::note_in_place_whole(quick_key);
            if meta.algorithmic || body.len() > stream::STREAM_AFTER {
                QUICK.record(quick_key, f64::INFINITY);
            } else if stats.status == CursorStatus::Complete {
                let ms = meta.quick_began.elapsed().as_secs_f64() * 1000.0;
                QUICK.record(quick_key, ms);
            }
            let mut timing = stats.timing.clone();
            timing.serialize_ms = serialize_ms;
            let report = RequestReport {
                operation: Some(Op::Query),
                rows: Some(stats.emitted_rows),
                timing: Some(timing),
                serialize_ms: Some(serialize_ms),
                response_bytes: Some(bytes),
                mem_peak_bytes: Some(stats.mem_peak_bytes),
                rows_produced: Some(stats.rows_produced),
                cursor_status: Some(stats.status),
                transport_wait_ms: Some(0.0),
                geo_work: geo,
                ..Default::default()
            };
            let deferred = DeferredReport::default();
            deferred.producer_done(report);
            let receipt = meta.receipt.as_ref().and_then(|r| r.header(Some(&stats)));
            let mut response = build_cursor_headers(
                &ds,
                params,
                uri,
                &meta.inferences,
                meta.seq,
                meta.resolved.as_ref(),
                meta.derived.as_deref(),
                meta.fmt.content_type,
                stats.describe_truncated,
                receipt,
                Body::from(body),
            );
            response.extensions_mut().insert(deferred);
            Ok(response)
        }
        InPlaceWork::CursorFailed {
            error,
            plan,
            bytes,
            meta,
            stats,
            serialize_ms,
            geo,
        } => {
            QUICK.record(quick_key, f64::INFINITY);
            let end = stream::StreamEnd {
                bytes,
                serialize_ms,
                error: Some(match &error {
                    Error::BudgetExceeded(b) => Error::BudgetExceeded(*b),
                    Error::Timeout => Error::Timeout,
                    Error::Cancelled => Error::Cancelled,
                    other => Error::Io(std::io::Error::other(other.to_string())),
                }),
                disconnected: false,
                rows: None,
                committed: false,
            };
            let (outcome, budget) = end.outcome();
            let mut timing = stats.as_ref().map(|s| s.timing.clone());
            if let Some(t) = &mut timing {
                t.serialize_ms = serialize_ms;
            }
            let report = RequestReport {
                operation: Some(Op::Query),
                outcome,
                budget,
                rows: None,
                timing,
                serialize_ms: Some(serialize_ms),
                response_bytes: Some(bytes),
                mem_peak_bytes: stats.as_ref().map(|s| s.mem_peak_bytes),
                rows_produced: stats.as_ref().map(|s| s.rows_produced),
                cursor_status: stats.as_ref().map(|s| s.status),
                transport_wait_ms: Some(0.0),
                geo_work: geo,
                ..Default::default()
            };
            let deferred = DeferredReport::default();
            deferred.producer_done(report);
            let mut api_err = with_timeout(ApiError::from(error), timeout);
            if let (Some(plan), Some(body)) = (plan, api_err.1.as_object_mut()) {
                body.insert("plan".into(), plan);
                body.insert("commit".into(), meta.seq.into());
            }
            let mut response = api_err.into_response();
            response.extensions_mut().insert(deferred);
            Ok(response)
        }
        InPlaceWork::CursorHandoff {
            mut writer,
            w,
            control,
            meta,
            began,
        } => {
            #[cfg(test)]
            route_stats::note_in_place_handoff(quick_key);
            let completed: Arc<parking_lot::Mutex<Option<Ended>>> = Default::default();
            let stats_slot = completed.clone();
            let ended: Arc<parking_lot::Mutex<Option<CursorStats>>> = Default::default();
            let ended_slot = ended.clone();
            let failed_plan: Arc<parking_lot::Mutex<Option<serde_json::Value>>> =
                Default::default();
            let plan_slot = failed_plan.clone();
            let sent_rows: Arc<parking_lot::Mutex<Option<u64>>> = Default::default();
            let sent_slot = sent_rows.clone();
            let deferred = DeferredReport::default();
            let final_report = deferred.clone();
            let sparkles_error_plan = meta.fmt.sparkles_error_plan;
            let keep_plan = sparkles_runtime::otel::wants_plan(meta.t0);
            let shared = SharedReportState {
                began,
                kind: meta.fmt.kind,
                t0: meta.t0,
                waits: control.clone(),
                // a watched query never runs in place
                progress: None,
            };
            let serialized = stream::finish_handoff_controlled(
                w,
                control,
                timeouts,
                began,
                move |switched, w| {
                    if let Err(error) = switched {
                        writer.fail_output(&error);
                        *sent_slot.lock() = Some(writer.rows_written());
                        if sparkles_error_plan {
                            *plan_slot.lock() = writer.plan_value();
                        }
                        *stats_slot.lock() = Some((
                            writer.stats(),
                            span_plan(keep_plan, writer.plan()),
                            sparkles_runtime::geo::cursor_plan_work(writer.plan()),
                        ));
                        return Err(error);
                    }
                    let res = writer.finish(w);
                    let res = res
                        .map(|_| ())
                        .map_err(|e| w.as_ref().expect("handoff writer").classify(e));
                    *sent_slot.lock() = Some(writer.rows_written());
                    if res.is_err() && sparkles_error_plan {
                        *plan_slot.lock() = writer.plan_value();
                    }
                    *stats_slot.lock() = Some((
                        writer.stats(),
                        span_plan(keep_plan, writer.plan()),
                        sparkles_runtime::geo::cursor_plan_work(writer.plan()),
                    ));
                    res
                },
                move |end| {
                    finish_stream_end(
                        end,
                        completed.lock().take(),
                        *sent_rows.lock(),
                        &ended_slot,
                        &final_report,
                        &shared,
                    );
                },
            )
            .await;
            let quick = Some((quick_key, meta.quick_began));
            let resp = finish_serialized_response(
                &ds,
                params,
                uri,
                guard,
                timeout,
                meta,
                quick,
                serialized,
                &ended,
                &failed_plan,
                deferred,
            )?;
            Ok(resp)
        }
        InPlaceWork::CursorFallback { cursor, meta } => {
            let resp = serve(
                ds,
                *cursor,
                meta.seq,
                meta.resolved,
                Serve {
                    timeouts,
                    params: Params(params.0.clone()),
                    uri: uri.clone(),
                    guard,
                    limit,
                    fmt: meta.fmt,
                    prefixes: prefix_map,
                    io,
                    timeout,
                    inferences: meta.inferences,
                    receipt: meta.receipt,
                    t0: meta.t0,
                    quick: Some((quick_key, meta.quick_began)),
                },
            )
            .await?;
            Ok(resp)
        }
    }
}

fn query_failure_error(f: Box<sparkles::sparql::Failed>, failed_plan: bool, seq: u64) -> ApiError {
    let mut e: ApiError = f.error.into();
    if failed_plan && let (Some(plan), Some(body)) = (f.plan, e.1.as_object_mut()) {
        let value = sparkles::sparql::depth::with_stack(plan.depth(), move || {
            serde_json::to_value(&plan).unwrap_or_default()
        });
        body.insert("plan".into(), value);
        body.insert("commit".into(), seq.into());
    }
    e
}

/// Answer an opened execution, writing a cursor's batches as they come.
pub(super) async fn serve(
    ds: Arc<Dataset>,
    mut cursor: QueryExecution,
    seq: u64,
    resolved: Option<sparkles::history::Resolved>,
    serve: Serve,
) -> ApiResult {
    let Serve {
        timeouts,
        params,
        uri,
        guard,
        limit,
        fmt,
        prefixes: prefix_map,
        io,
        timeout,
        inferences,
        receipt,
        t0,
        quick,
    } = serve;
    let send = params.get("send").and_then(|s| s.parse::<usize>().ok());
    let derived = cursor.reasoning();
    let algorithmic = cursor.uses_algorithms();
    let kind = cursor.kind();
    let write_fmt = fmt;
    let write_receipt = receipt.clone();
    let prefixes = prefix_map
        .iter()
        .map(|(a, b)| (a.clone(), b.clone()))
        .collect::<Vec<_>>();
    let control = stream::StreamControl::new(
        cursor.cancellation_token(),
        cursor.deadline(),
        cursor.deadline_pause(),
        timeout,
    );
    let completed: Arc<parking_lot::Mutex<Option<Ended>>> = Default::default();
    let stats_slot = completed.clone();
    let ended: Arc<parking_lot::Mutex<Option<CursorStats>>> = Default::default();
    let ended_slot = ended.clone();
    let failed_plan: Arc<parking_lot::Mutex<Option<serde_json::Value>>> = Default::default();
    let plan_slot = failed_plan.clone();
    let sent_rows: Arc<parking_lot::Mutex<Option<u64>>> = Default::default();
    let sent_slot = sent_rows.clone();
    let deferred = DeferredReport::default();
    let final_report = deferred.clone();
    let began = Instant::now();
    let keep_plan = sparkles_runtime::otel::wants_plan(t0);
    let shared = SharedReportState {
        began,
        kind,
        t0,
        waits: control.clone(),
        // only an answer that began in place comes here, which a watched query's does not
        progress: None,
    };
    let dataset_id = ds.store.dataset_id().to_string();
    // A request that asked for streaming gets its first bytes after the first batch.
    let early = quick.is_none();
    let serialized = stream::serialize_controlled(
        limit,
        control,
        early,
        timeouts,
        move |writer| {
            write_cursor_execution(
                &mut cursor,
                writer,
                seq,
                &dataset_id,
                io.as_deref(),
                write_receipt.as_ref(),
                send,
                &prefix_map,
                &prefixes,
                &write_fmt,
                None,
                &sent_slot,
                &plan_slot,
                &stats_slot,
                keep_plan,
                None,
            )
        },
        move |end| {
            finish_stream_end(
                end,
                completed.lock().take(),
                *sent_rows.lock(),
                &ended_slot,
                &final_report,
                &shared,
            );
        },
    )
    .await;
    let quick_began = quick.map_or(began, |(_, b)| b);
    finish_serialized_response(
        &ds,
        &params,
        &uri,
        guard,
        timeout,
        OpenMeta {
            seq,
            resolved,
            derived,
            inferences,
            algorithmic,
            fmt,
            receipt,
            t0,
            quick_began,
        },
        quick,
        serialized,
        &ended,
        &failed_plan,
        deferred,
    )
}

/// A body that keeps its query registered until the client has read it or gone away. The
/// abort of a timed body ends a watched query before that
/// ([`end_on`](Registration::end_on)), since nobody may poll or drop the body then.
struct CancelBody {
    /// Dropped before the body, so that the query is cancelled and its end is settled
    /// before the producer finds that nobody reads.
    guard: Registration,
    inner: BodyDataStream,
}

impl CancelBody {
    fn new(mut guard: Registration, inner: BodyDataStream) -> Self {
        guard.answering();
        Self { guard, inner }
    }
}

impl Stream for CancelBody {
    type Item = Result<Bytes, axum::Error>;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let next = Pin::new(&mut this.inner).poll_next(cx);
        match &next {
            Poll::Ready(None) => this.guard.answered(None),
            Poll::Ready(Some(Err(error))) => this.guard.answered(transport_failure(error)),
            _ => {}
        }
        next
    }
}

/// The outcome of a body whose own timers or cancellation ended it, which its producer
/// reports only later. Any other failure was the producer's to tell.
fn transport_failure(error: &axum::Error) -> Option<progress::Outcome> {
    let mut cause = std::error::Error::source(error);
    while let Some(error) = cause {
        if let Some(io) = error.downcast_ref::<std::io::Error>() {
            return match io.kind() {
                std::io::ErrorKind::TimedOut => Some(progress::Outcome::Timeout),
                std::io::ErrorKind::ConnectionAborted => Some(progress::Outcome::Cancelled),
                _ => None,
            };
        }
        cause = error.source();
    }
    None
}

/// Test-only counters of which cursor route handled a request (keyed by quick-query key
/// or global total), so router tests can assert in-place whole, in-place hand-off, and
/// pool-routed execution deterministically under parallel test runs.
#[cfg(test)]
pub mod route_stats {
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) static POOL_STREAMING: AtomicU64 = AtomicU64::new(0);
    pub(super) static IN_PLACE_WHOLE: LazyLock<Mutex<HashMap<u64, u64>>> =
        LazyLock::new(Default::default);
    pub(super) static IN_PLACE_HANDOFF: LazyLock<Mutex<HashMap<u64, u64>>> =
        LazyLock::new(Default::default);
    pub(super) static POOL_AUTO: LazyLock<Mutex<HashMap<u64, u64>>> =
        LazyLock::new(Default::default);

    pub(super) fn note_pool_streaming() {
        POOL_STREAMING.fetch_add(1, Ordering::Relaxed);
    }
    pub(super) fn note_in_place_whole(key: u64) {
        *IN_PLACE_WHOLE.lock().entry(key).or_default() += 1;
    }
    pub(super) fn note_in_place_handoff(key: u64) {
        *IN_PLACE_HANDOFF.lock().entry(key).or_default() += 1;
    }
    pub(super) fn note_pool_auto(key: u64) {
        *POOL_AUTO.lock().entry(key).or_default() += 1;
    }

    pub fn in_place_whole(key: u64) -> u64 {
        IN_PLACE_WHOLE.lock().get(&key).copied().unwrap_or(0)
    }
    pub fn in_place_handoff(key: u64) -> u64 {
        IN_PLACE_HANDOFF.lock().get(&key).copied().unwrap_or(0)
    }
    pub fn pool_auto(key: u64) -> u64 {
        POOL_AUTO.lock().get(&key).copied().unwrap_or(0)
    }
    pub fn pool_streaming() -> u64 {
        POOL_STREAMING.load(Ordering::Relaxed)
    }
}
