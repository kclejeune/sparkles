//! SPARQL 1.1 Protocol query, update, explain, and dataset-root dispatch handlers.

use super::*;

pub(crate) mod parse_cache;

use sparkles::sparql::update::ParsedUpdate;

pub(super) async fn dataset_root(
    st: St,
    Path(name): Path<String>,
    p: Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Body,
) -> ApiResult {
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    // the auth layer granted a form POST read access, since only its body tells a query
    // from an update: every other operation is re-checked here
    let form = method == Method::POST && ct == "application/x-www-form-urlencoded";
    let query = params.has("query") || ct == "application/sparql-query";
    let update = params.has("update") || ct == "application/sparql-update";
    // Fuseki dispatches a patch sent to the dataset by its content type
    if method == Method::POST && patch::is_patch_type(&ct) && !query && !update {
        return patch::apply(st, Path(name), p, uri, headers, body).await;
    }
    if !(form || query || update) {
        // a Graph Store request: its body streams
        return gsp(st, Path(name), p, method, uri, headers, body).await;
    }
    let l = &st.limits;
    let (limit, flag) = if query {
        (l.max_query_body_bytes, "--max-query-body-mb")
    } else if update {
        (l.max_update_body_bytes, "--max-update-body-mb")
    } else {
        // a query or an update, as the body will tell
        match (l.max_query_body_bytes, l.max_update_body_bytes) {
            (Some(q), Some(u)) if q > u => (Some(q), "--max-query-body-mb"),
            (Some(_), Some(u)) => (Some(u), "--max-update-body-mb"),
            _ => (None, ""),
        }
    };
    let body = read_body(body, limit, flag).await?;
    if form {
        params.extend_form(&body);
    }
    if params.has("query") || ct == "application/sparql-query" {
        if form && (body.len() as u64) > l.max_query_body_bytes.unwrap_or(u64::MAX) {
            return Err(err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request body exceeds --max-query-body-mb",
            ));
        }
        // Form POSTs on `/{ds}` without URL `query=` defer `minCommit` / `at=commit:N`
        // waits until form decoding distinguishes queries from updates (P2-3).
        if form
            && !query
            && let Some(resp) = sparkles_runtime::replication::admin::enforce_min_commit_wait(
                &st, &name, &params, &headers,
            )
            .await
        {
            return Ok(resp);
        }
        return query_endpoint(st, Path(name), p, method, uri, headers, QueryBody(body)).await;
    }
    if params.has("update") || ct == "application/sparql-update" {
        // SPARQL 1.1 Protocol: updates only by POST
        if method != Method::POST {
            return Err(err(
                StatusCode::METHOD_NOT_ALLOWED,
                "use POST for SPARQL Update",
            ));
        }
        if let Some(denied) = sparkles_runtime::auth::dataset_denial(
            &st,
            &p,
            &headers,
            &name,
            Level::Write,
            sparkles_runtime::auth::Endpoint::Update,
        ) {
            return Ok(denied);
        }
        if let Some(fenced) = sparkles_runtime::replication::admin::check_write_fenced(&st, &name) {
            return Ok(fenced);
        }
        return update_endpoint(st, Path(name), p, uri, headers, UpdateBody(body)).await;
    }
    // a form with neither a query nor an update: refused as the write any other POST body
    // would be, and never taken for an RDF payload
    if let Some(denied) = sparkles_runtime::auth::dataset_denial(
        &st,
        &p,
        &headers,
        &name,
        Level::Write,
        sparkles_runtime::auth::Endpoint::Update,
    ) {
        return Ok(denied);
    }
    dataset(&st, &name)?;
    Err(err(
        StatusCode::BAD_REQUEST,
        "missing 'query' or 'update' parameter",
    ))
}

pub(super) async fn query_endpoint(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    // a GET without a query that asks for RDF: the service description
    if let Some(format) = sd::requested(&method, &params, &headers) {
        return sd::describe(st, ds, p, headers, uri.path().to_string(), format).await;
    }
    let ct = content_type(&headers);
    let query = match (method.clone(), ct.as_str()) {
        (Method::POST, "application/sparql-query") => String::from_utf8_lossy(&body).into_owned(),
        (Method::POST, "application/x-www-form-urlencoded") => {
            params.extend_form(&body);
            params.get("query").unwrap_or_default().to_string()
        }
        (Method::GET | Method::HEAD | Method::POST, _) => {
            params.get("query").unwrap_or_default().to_string()
        }
        _ => return Err(err(StatusCode::METHOD_NOT_ALLOWED, "use GET or POST")),
    };
    if query.trim().is_empty() {
        if params.has("update") {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "SPARQL Update must be sent to the update endpoint",
            ));
        }
        return Err(err(StatusCode::BAD_REQUEST, "missing 'query' parameter"));
    }
    sparkles_runtime::obs::log_query_text(&query);
    run_query(st, ds, p, uri, headers, params, query, Default::default()).await
}

/// The query of the startup warm-up ([`crate::warm`]) on `ds`, run as `/{ds}/sparql`
/// runs a request from a local caller, without the layers in front of the handler.
pub async fn warm_up_query(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    uri: Uri,
    headers: HeaderMap,
    query: String,
) -> ApiResult {
    let params = Params::from_query(&uri);
    run_query(
        st,
        ds,
        Principal::local(),
        uri,
        headers,
        params,
        query,
        Default::default(),
    )
    .await
}

/// What the blocking part of a query gave: a materialized result, or a cursor that
/// automatic execution opened. The result stays unboxed: it is moved once, and every
/// eager query would pay for a box.
#[allow(clippy::large_enum_variant)]
pub(super) enum Ran {
    Eager(sparkles::sparql::QueryResult),
    Cursor(Box<sparkles::sparql::QueryExecution>),
}

/// The eager trial of a text that [`inline::QuickQueries::claim_trial`] gave a request,
/// released when the last clone drops: the request's own once it has recorded the run, and
/// the blocking work's once that work has ended, even after its client left.
pub struct TrialClaim {
    key: u64,
    token: u64,
}

impl Drop for TrialClaim {
    fn drop(&mut self) {
        QUICK.end_trial(self.key, self.token);
    }
}

/// `opts` for runs that count as one request: a relative timeout becomes one deadline from
/// now, and the runs share one count of rows produced and one outbound budget. A timeout
/// too large for a deadline stays relative, so that the run refuses it as it would alone.
pub fn one_request(opts: &sparkles::sparql::QueryOptions) -> sparkles::sparql::QueryOptions {
    let mut shared = opts.clone();
    if let Some(timeout) = shared.timeout
        && let Some(deadline) = std::time::Instant::now().checked_add(timeout)
    {
        shared.timeout = None;
        shared.deadline = Some(shared.deadline.map_or(deadline, |d| d.min(deadline)));
    }
    shared.work.get_or_insert_with(Default::default);
    if shared.outbound_budget.is_none() {
        shared.outbound_budget = Some(sparkles::outbound::RequestBudget::new(&shared.outbound));
    }
    shared
}

/// Whether a run failed for want of query memory, the failure after which a cursor that
/// keeps to the budget may still answer.
pub(super) fn outgrew_memory(e: &sparkles::Error) -> bool {
    matches!(e, sparkles::Error::BudgetExceeded(b)
        if matches!(b.kind, BudgetKind::Memory | BudgetKind::ServerMemory))
}

/// Run a query as `/{ds}/sparql` does: the request's budgets, graph view, result format
/// and history parameters, with `bindings` as initial bindings (stored queries).
#[allow(clippy::too_many_arguments)]
pub async fn run_query(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    p: Principal,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    query: String,
    bindings: sparkles::stored::Bindings,
) -> ApiResult {
    let io = io_profile(&params, &p)?;
    let requested = match params.get("execution") {
        None => None,
        Some(name) => Some(sparkles::sparql::ExecutionMode::parse(name).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "execution must be eager, streaming or auto",
            )
        })?),
    };
    let mut opts = CallerContext::for_caller(&st, &ds, &p)
        .options(&params, sparkles_runtime::auth::Endpoint::Query);
    query_reasoning(&st, &ds, &params, &mut opts)?;
    opts.aggregate_errors = aggregate_errors_param(&params)?.or(opts.aggregate_errors);
    // budgets the request asked for, never above the server's
    let asked = budgets::Overrides::parse(&params)?;
    asked.apply(&mut opts);
    opts.describe = describe::request_options(&ds, &params)?;
    // a SERVICE call to this server runs in process, as this caller
    self_service::install(&st, &mut opts, &p);
    // a client that disconnects drops this future: the flag stops the query at its
    // next check
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    #[cfg(test)]
    {
        *algo::probe::current().cancel.lock() = Some(cancel.clone());
    }
    opts.cancel = Some(cancel);
    let limit = asked.result_limit(st.limits.max_result_bytes);
    let sfmt = solutions_format(&params, &headers);
    let thrift = results_thrift(&params, &headers);
    // Only the Sparkles formats carry the plan, in the answer or in the body of an error.
    // Any other answer leaves out the plan's patterns, which a plain query would
    // otherwise name for nobody (item 180).
    opts.no_plan_patterns = sfmt != SolutionsFormat::Sparkles && !params_wants_sparkles(&headers);
    // Automatic execution decides once the query is planned, and a plan it keeps eager
    // continues below exactly as an eager request does. The policy runs a request with
    // initial bindings eagerly without asking, since they rule out every automatic plan.
    let execution = sparkles::sparql::choose_execution(&sparkles::sparql::Consumer {
        requested,
        default: st.default_execution,
        initial_bindings: !bindings.initial.is_empty() || !bindings.lists.is_empty(),
        ..Default::default()
    })
    .map_err(|e| err(StatusCode::BAD_REQUEST, e.message()))?;
    let auto = execution == sparkles::sparql::ExecutionMode::Auto;
    if execution == sparkles::sparql::ExecutionMode::Streaming {
        let rdf_format = rdf_format(&params, &headers, false);
        let native_graph = params_wants_sparkles(&headers);
        opts.initial_bindings = bindings.initial;
        opts.list_bindings = bindings.lists;
        let prefixes = sparkles_runtime::settings::prefixes::bound(&st, &ds);
        return cursor::run(
            ds,
            cursor::Request {
                timeouts: stream_timeouts(&st),
                query,
                options: opts,
                params,
                uri,
                guard: _cancel_on_drop,
                limit,
                format: sfmt,
                thrift,
                rdf_format,
                native_graph,
                prefixes,
                io,
            },
        )
        .await;
    }
    let rfmt = rdf_format(&params, &headers, false);
    let send = params.get("send").and_then(|s| s.parse::<usize>().ok());
    let prefixes = sparkles_runtime::settings::prefixes::bound(&st, &ds);
    let with_extra = !opts.default_graph_extra.is_empty();
    let at = history::at_param(&params)?;
    let timeout = opts.timeout;
    // a query that was quick last time runs in place (see `inline`); past states are
    // resolved on the blocking pool, since opening one may read from disk
    let quick_key = if bindings.is_empty() {
        inline::QuickQueries::key(&ds.name, &query)
    } else {
        let mut parts: Vec<String> = bindings
            .initial
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        for (k, vs) in &bindings.lists {
            parts.push(format!(
                "{k}=[{}]",
                vs.iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        inline::QuickQueries::key(&ds.name, &format!("{query}\n{}", parts.join("\n")))
    };
    opts.initial_bindings = bindings.initial;
    opts.list_bindings = bindings.lists;
    // A graph-algorithm call can take milliseconds on a cached projection and much
    // longer after a commit, and work in place cannot stop when its client goes away.
    // The first run of a query decides from its parsed algebra whether it has a SERVICE
    // of the algorithm namespace, so a prefixed name counts like the full IRI, and a
    // query that does is never remembered as quick and so never runs in place.
    let history = if at.is_none() && inline::available() {
        QUICK.history(quick_key)
    } else {
        inline::History::Slow
    };
    let quick = match history {
        inline::History::Quick(execution) => Some(execution),
        inline::History::Unseen | inline::History::Slow | inline::History::TryEager => None,
    };
    // The first run of a text the server has not seen runs in place too when a timeout
    // bounds it, since the blocking pool costs a first request about 2 ms (see
    // `inline`). It cannot be cancelled when its client disconnects, only by its
    // timeout, and a slow run sends the text's later runs to the blocking pool.
    let first_run = history == inline::History::Unseen
        && timeout.is_some()
        && inline::first_run_in_place(&query)
        && inline::idle_for_first_run();
    let in_place = quick.is_some() || first_run;
    if first_run {
        // Until a run of the text ends quick and whole, it counts as slow, so a first run
        // that fails, stops early or fails to serialize sends the next runs to the pool,
        // and so does a concurrent request for the same text.
        QUICK.record(quick_key, f64::INFINITY);
    }
    // SELECT and graph queries retain their quick eager shortcut. ASK can be quick
    // because its native execution avoids eager candidate storage, so it must keep
    // automatic admission even when scheduled in place. A first run has no history, so
    // it keeps automatic execution as on the blocking pool.
    // A text whose automatic cursor answered whole but slowly runs eagerly once, on the
    // blocking pool, so that it settles in the faster mode (see `inline`). One request
    // claims the trial, and requests that overlap it keep automatic execution.
    // The claim ends when both this request and its blocking work are done, whether the
    // request answers, fails or its client leaves.
    let claim = if auto && history == inline::History::TryEager {
        QUICK.claim_trial(quick_key).map(|token| {
            Arc::new(TrialClaim {
                key: quick_key,
                token,
            })
        })
    } else {
        None
    };
    let trial = claim.is_some();
    let auto = auto
        && !trial
        && (first_run || !in_place || quick == Some(inline::QuickExecution::PreserveAuto));
    #[cfg(test)]
    let force_pool = {
        let probe = algo::probe::current();
        probe.completion.is_some() || probe.after_write.is_some()
    };
    #[cfg(not(test))]
    let force_pool = false;
    let (r, seq, resolved, t0, _began, cancel_guard, prefixes) = if auto || trial {
        let native_graph = params_wants_sparkles(&headers);
        let auto_req = cursor::AutoRequest {
            timeouts: stream_timeouts(&st),
            query,
            options: opts,
            at,
            params: &params,
            uri: &uri,
            guard: _cancel_on_drop,
            limit,
            format: sfmt,
            thrift,
            rdf_format: rfmt,
            native_graph,
            prefixes,
            io: io.clone(),
            quick_key,
            auto,
            trial,
            claim: claim.clone(),
        };
        let outcome = if in_place && !force_pool {
            inline::note_in_place(quick_key);
            cursor::run_in_place(ds.clone(), auto_req).await?
        } else {
            cursor::run_auto_pool(ds.clone(), auto_req).await?
        };
        match outcome {
            cursor::AutoOutcome::Responded(resp) => return Ok(resp),
            cursor::AutoOutcome::Eager {
                result,
                seq,
                resolved,
                t0,
                began,
                guard,
                prefixes,
            } => (result, seq, resolved, t0, began, guard, prefixes),
        }
    } else {
        // Eager execution (either explicit `execution=eager` or quick eager shortcut).
        let failed_plan = sfmt == SolutionsFormat::Sparkles;
        let run = {
            let ds = ds.clone();
            let claim = claim.clone();
            move || {
                let _claim = claim;
                let t = std::time::Instant::now();
                let t0 = sparkles_runtime::otel::start();
                let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
                let seq = snap.commit;
                let ran = parse_cache::query_with_plan_cached(snap, &query, &opts);
                if let Err(f) = &ran
                    && outgrew_memory(&f.error)
                {
                    // a cursor that keeps to the budget stays the text's mode
                    QUICK.record_eager_failure(quick_key);
                }
                let r = match ran {
                    Ok(r) => r,
                    Err(f) => {
                        let mut e: ApiError = f.error.into();
                        if failed_plan
                            && let (Some(plan), Some(body)) = (f.plan, e.1.as_object_mut())
                        {
                            let value =
                                sparkles::sparql::depth::with_stack(plan.depth(), move || {
                                    serde_json::to_value(&plan).unwrap_or_default()
                                });
                            body.insert("plan".into(), value);
                            body.insert("commit".into(), seq.into());
                        }
                        return Err(e);
                    }
                };
                tracing::debug!(target: "sparkles::http", "query executed in {:?} ({} results)", t.elapsed(), r.len());
                Ok((r, seq, resolved, t0, t))
            }
        };
        let ran = if in_place {
            inline::note_in_place(quick_key);
            inline::run(run).and_then(|r| r)
        } else {
            blocking(run).await
        };
        if ran.is_err() {
            // a query that failed (a timeout, say) is not known to be quick any more
            QUICK.record(quick_key, f64::INFINITY);
        }
        let (r, seq, resolved, t0, began) = ran.map_err(|e| with_timeout(e, timeout))?;
        (r, seq, resolved, t0, began, _cancel_on_drop, prefixes)
    };
    let algorithmic = r.uses_algorithms();
    let metadata = r.clone();
    let derived = metadata.reasoning();
    let query_ms = r.timing.total_ms;
    let cells = r.len().saturating_mul(r.variables().len().max(3));
    let is_ask = r.kind == QueryKind::Ask;
    let is_graph = !matches!(r.kind, QueryKind::Select | QueryKind::Ask);
    let truncated = r.describe_truncated;
    let sparkles_doc =
        sfmt == SolutionsFormat::Sparkles && (!is_graph || params_wants_sparkles(&headers));
    if let Some(l) = limit
        && r.kind == QueryKind::Select
    {
        // refuse before serializing when even the smallest encoding is too large
        let rows = send.map_or(r.len(), |s| s.min(r.len()));
        let min = sfmt.min_bytes(rows, r.variables().len());
        if min > l {
            return Err(Error::BudgetExceeded(sparkles::Budget {
                kind: BudgetKind::ResultBytes,
                limit: l,
                requested: min,
            })
            .into());
        }
    }
    // SPARQL Results Thrift is written for SELECT; ASK falls back to the negotiated format
    let thrift = thrift && r.kind == QueryKind::Select && !sparkles_doc;
    let solutions_format = if thrift {
        results::Format::ResultsThrift
    } else {
        results::Format::Solutions(sfmt)
    };
    let ct: String = if sparkles_doc {
        SolutionsFormat::Sparkles.media_type().into()
    } else if is_graph {
        rfmt.media_type().into()
    } else if thrift {
        jena_formats::RESULTS_THRIFT.into()
    } else {
        sfmt.media_type().into()
    };
    // Fuseki's `force-accept`: the same body, labelled plain text (for browsers)
    let ct = if params.has("force-accept") {
        "text/plain; charset=utf-8".to_string()
    } else {
        ct
    };
    let report = RequestReport {
        operation: Some(Op::Query),
        rows: Some(r.len() as u64),
        mem_peak_bytes: Some(r.mem_peak_bytes),
        rows_produced: Some(r.rows_produced),
        timing: Some(r.timing.clone()),
        geo_work: sparkles_runtime::geo::plan_work(r.plan()),
        ..Default::default()
    };
    // The repeatable serializer owns and borrows the immutable result on each
    // attempt; a bounded trial can retry without cloning its tables.
    let dataset_id = ds.store.dataset_id().to_string();
    let attempted_ms = std::cell::Cell::new(0.0);
    // the rows the last attempt wrote whole, for the report of a body it stopped partway
    let sent_rows = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let rows_written = sent_rows.clone();
    // The retained answer decodes under the query's own cancel flag, so the request's
    // cancel guard must outlive the handler while a streamed body is written. The
    // response body holds it, so a client that leaves still cancels the writer.
    let write = move |w: &mut LimitedWriter<stream::SwitchWriter>| -> sparkles::Result<()> {
        let ts = std::time::Instant::now();
        let sent = results::RowCount::with_ledger(w.get_ref().ledger());
        let written = serialize_result(
            &r,
            w,
            sparkles_doc,
            is_graph,
            solutions_format,
            rfmt,
            send,
            &prefixes,
            seq,
            &dataset_id,
            io.as_deref(),
            &sent,
        );
        rows_written.store(sent.get(), std::sync::atomic::Ordering::Relaxed);
        // phase spans once serialization has ended (the request span is current here)
        attempted_ms.set(attempted_ms.get() + ts.elapsed().as_secs_f64() * 1000.0);
        if !w.get_ref().deferred() {
            sparkles_runtime::otel::query_done(t0, &r, attempted_ms.get());
        }
        written
    };
    // A streamed body is reported once it ends, as a cursor's is, so that a body that
    // the result-size budget or an error stopped partway is logged with its outcome and
    // the rows it holds instead of as a complete answer.
    let deferred = sparkles_runtime::obs::DeferredReport::default();
    let stream_report = deferred.clone();
    let streamed_base = report.clone();
    let on_stream_end = move |end: stream::StreamEnd| {
        stream_end_log("query", &end);
        let (outcome, budget) = end.outcome();
        // the same rule as the cursor route's, which a pre-commit failure never reaches
        // here today, since its error response is logged from its own report
        let rows = end.reported_rows(
            Some(sent_rows.load(std::sync::atomic::Ordering::Relaxed)),
            streamed_base.rows,
        );
        stream_report.producer_done(RequestReport {
            outcome,
            budget,
            rows,
            response_bytes: Some(end.bytes),
            serialize_ms: Some(end.serialize_ms),
            ..streamed_base
        });
    };
    // Try small answers in place; actual encoded bytes decide whether the answer
    // must switch to the blocking serializer, even with very few result cells.
    let body = if in_place && cells <= inline::QUICK_RESULT_CELLS {
        stream::serialize_quick_timed(limit, stream_timeouts(&st), write, on_stream_end).await
    } else {
        stream::serialize_timed(limit, stream_timeouts(&st), write, on_stream_end).await
    };
    // a run whose answer could not be written is not known to be quick any more
    let body = body.inspect_err(|_| QUICK.record(quick_key, f64::INFINITY))?;
    let abort = body.abort_handle();
    let (body, report, deferred) = match body {
        stream::Serialized::Whole { body, serialize_ms } => {
            let ms = if algorithmic {
                f64::INFINITY
            } else {
                query_ms + serialize_ms
            };
            if is_ask {
                QUICK.record_ask(quick_key, ms);
            } else {
                QUICK.record(quick_key, ms);
            }
            let report = RequestReport {
                response_bytes: Some(body.len() as u64),
                serialize_ms: Some(serialize_ms),
                ..report
            };
            (axum::body::Body::from(body), report, None)
        }
        stream::Serialized::Streamed(body) | stream::Serialized::Timed { body, .. } => {
            QUICK.record(quick_key, f64::INFINITY);
            let body = axum::body::Body::new(CancelBody {
                inner: body,
                _cancel: cancel_guard,
            });
            (body, report, Some(deferred))
        }
    };
    let mut resp = with_commit(
        ([(header::CONTENT_TYPE, ct)], body).into_response(),
        &ds,
        seq,
    );
    if truncated {
        resp.headers_mut().insert(
            describe::SPARKLES_DESCRIBE_TRUNCATED,
            header::HeaderValue::from_static("true"),
        );
    }
    let resp = history::history_headers(resp, resolved.as_ref(), &uri);
    let resp = with_reasoning(resp, derived);
    // freshness is reported for the live state only, and for a stale materialization
    // that `auto` read at a historical commit
    let mut resp = match &resolved {
        Some(r) if r.historical => with_historical_stale_read(resp, derived),
        _ => with_inferences(
            resp,
            &ds,
            with_extra && derived.as_ref().is_none_or(|a| a.reads_inferred()),
            seq,
        ),
    };
    if let Some(abort) = abort {
        resp.extensions_mut().insert(abort);
    }
    match deferred {
        Some(deferred) => {
            resp.extensions_mut().insert(deferred);
            Ok(resp)
        }
        None => Ok(report.attach(resp)),
    }
}

/// The I/O profile a request asked for with `profile=io`, started before the query is
/// parsed so that it covers the resolution of the query's constants. The profile counts the
/// reads of the whole process, so only a caller with the `metrics` permission may ask for it
/// (without authentication everyone has it), and any other value is refused. An eager
/// response drops the profile once its metadata is written, and a streaming one keeps it
/// until the body ends.
pub fn io_profile(
    params: &Params,
    p: &Principal,
) -> ApiResult<Option<Arc<sparkles::ioacct::Profile>>> {
    match params.get("profile") {
        None => Ok(None),
        Some("io") if p.has(sparkles_runtime::auth::ServerPerm::Metrics) => {
            Ok(Some(Arc::new(sparkles::ioacct::Profile::start())))
        }
        Some("io") => Err(err(
            StatusCode::FORBIDDEN,
            "profile=io requires the metrics permission",
        )),
        Some(_) => Err(err(StatusCode::BAD_REQUEST, "profile must be io")),
    }
}

/// Query texts whose last run was quick (see `inline`).
pub static QUICK: std::sync::LazyLock<inline::QuickQueries> =
    std::sync::LazyLock::new(Default::default);

/// Serialize a query result: the Sparkles JSON document, an RDF graph or solutions in
/// `solutions`, a SPARQL result format or SPARQL Results Thrift.
#[allow(clippy::too_many_arguments)]
pub(super) fn serialize_result(
    r: &sparkles::sparql::QueryResult,
    w: &mut LimitedWriter<stream::SwitchWriter>,
    sparkles_doc: bool,
    is_graph: bool,
    solutions: results::Format,
    rfmt: OutFormat,
    send: Option<usize>,
    prefixes: &std::collections::BTreeMap<String, String>,
    seq: u64,
    dataset_id: &str,
    io: Option<&sparkles::ioacct::Profile>,
    sent: &results::RowCount,
) -> sparkles::Result<()> {
    let prefix_list: Vec<(String, String)>;
    let options = if sparkles_doc {
        results::WriteOptions {
            send,
            metadata: Some(results::NativeJsonMetadata {
                commit: seq,
                dataset_id,
                io,
            }),
            ..results::WriteOptions::new(
                results::Format::Solutions(SolutionsFormat::Sparkles),
                sent,
            )
        }
    } else if is_graph {
        prefix_list = prefixes
            .iter()
            .map(|(p, ns)| (p.clone(), ns.clone()))
            .collect();
        results::WriteOptions {
            prefixes: &prefix_list,
            ..results::WriteOptions::new(rfmt.format(), sent)
        }
    } else {
        results::WriteOptions {
            send,
            ..results::WriteOptions::new(solutions, sent)
        }
    };
    results::write(results::Source::Result(r), options, w).map(drop)
}

/// Log how a streamed response ended (its bytes are counted in the metrics).
pub(super) fn stream_end_log(what: &str, end: &stream::StreamEnd) {
    let (bytes, ms) = (end.bytes, end.serialize_ms);
    match &end.error {
        None => {
            tracing::debug!(target: "sparkles::http", bytes, serialize_ms = ms, "{what} stream finished")
        }
        Some(_) if end.disconnected => {
            tracing::debug!(target: "sparkles::http", bytes, "{what} stream: client disconnected")
        }
        Some(e) => tracing::warn!(target: "sparkles::http", bytes, "{what} stream aborted: {e}"),
    }
}

pub(super) fn params_wants_sparkles(h: &HeaderMap) -> bool {
    h.get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/x-sparkles+json"))
}

pub(super) async fn update_endpoint(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    UpdateBody(body): UpdateBody,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    let update = match ct.as_str() {
        "application/sparql-update" => String::from_utf8_lossy(&body).into_owned(),
        "application/x-www-form-urlencoded" => {
            params.extend_form(&body);
            params.get("update").unwrap_or_default().to_string()
        }
        _ => params.get("update").unwrap_or_default().to_string(),
    };
    history::reject_at(&params)?;
    if update.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "missing 'update' parameter"));
    }
    execute_update(st, ds, p, params, headers, update, |_| Ok(())).await
}

/// Run SPARQL Update `update` on `ds` for `p` as `/{ds}/update` does: the server's
/// outbound and file-load policy, the protocol's USING graphs, the update timeout and
/// budgets, the caller's graph view, in-process SERVICE, the write options of `params`
/// and `headers`, dry runs and the receipt. `adjust` changes the options last, as a stored
/// update binds its parameters.
pub async fn execute_update(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    p: Principal,
    params: Params,
    headers: HeaderMap,
    update: String,
    adjust: impl FnOnce(&mut QueryOptions) -> ApiResult<()>,
) -> ApiResult {
    sparkles_runtime::obs::log_query_text(&update);
    let mut opts = QueryOptions {
        allow_service: st.allow_service,
        outbound: st.outbound.clone(),
        file_loads: st.file_loads.clone(),
        // the protocol's USING and USING NAMED
        default_graph_uris: params.all("using-graph-uri"),
        named_graph_uris: params.all("using-named-graph-uri"),
        timeout: update_timeout(&st, &params),
        max_rows: Some(st.limits.max_rows),
        max_memory_bytes: st.limits.query_memory_bytes,
        max_rows_produced: st.limits.max_rows_produced,
        // the grant the request was admitted with. The dataset's pool serves a server
        // where admission did not run
        grant: sparkles_runtime::server_memory::current_grant(),
        pool: ds.dataset.query_options().pool,
        // the request's reading, else the dataset's
        aggregate_errors: aggregate_errors_param(&params)?,
        ..Default::default()
    };
    budgets::Overrides::parse(&params)?.apply(&mut opts);
    sparkles_runtime::auth::restrict(
        &mut opts,
        &p,
        &ds.name,
        sparkles_runtime::auth::Endpoint::Update,
    );
    // a SERVICE call to this server in the update's WHERE runs in process, as this caller
    self_service::install(&st, &mut opts, &p);
    opts.write = validation::write_options(&st, &params, &headers, opts.timeout)?;
    opts.write.graphs = opts.graphs.clone();
    opts.write.author = author(&p);
    adjust(&mut opts)?;
    // a client that disconnects drops this future: the update stops at its next check
    // (or while it waits for the writer lock) and commits nothing
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    opts.cancel = Some(cancel.clone());
    opts.write.cancel = Some(cancel);
    let wanted = receipt_wanted(&params, &headers);
    let timeout = opts.timeout;
    let restricted = opts.graphs.is_some();
    let dry = opts
        .write
        .dry_run
        .as_ref()
        .map(|d| {
            dry_run::Request::for_write(
                &st,
                &headers,
                &params,
                d,
                restricted,
                Some(&p),
                &ds,
                &opts.write,
            )
        })
        .transpose()?;
    // the response to the update's result: a dry run's preview, its statistics, or the
    // write's error
    let finish =
        move |ds: &Dataset, r: Result<sparkles::sparql::update::UpdateStats, Error>| match (r, dry)
        {
            (Err(Error::DryRun(p)), Some(d)) => Ok(d.respond(ds, &p)),
            (r, _) => r
                .map_err(|e| write_error(e, restricted))
                .map(|stats| update_response(ds, stats, wanted, restricted)),
        };
    // `parsed` carries the parse's own interval for the trace, so that a run on the
    // blocking pool after a busy writer does not move the parse span to the run
    let run = |ds: &Dataset, parsed: &Parsed, opts: &QueryOptions| {
        let stats = sparkles::sparql::update::update_parsed_as(
            &ds.store,
            &parsed.update,
            opts,
            sparkles::commit::CommitKind::Update,
        )?;
        sparkles_runtime::otel::update_done(parsed.span, &stats);
        Ok(stats)
    };
    // A small update is parsed here, once: the parse tells whether it only inserts or
    // deletes data, and the same parse runs in place and, when the writer is busy, on the
    // blocking pool. A larger update, and a stored update whose list bindings the parse
    // expands into each operation, is parsed on the blocking pool.
    if update.len() > inline::QUICK_UPDATE_BYTES
        || !opts.list_bindings.is_empty()
        || !inline::available()
    {
        return blocking(move || {
            let r = Parsed::parse(&update, &opts).and_then(|parsed| run(&ds, &parsed, &opts));
            finish(&ds, r)
        })
        .await
        .map_err(|e| with_timeout(e, timeout));
    }
    let parsed = match Parsed::parse(&update, &opts) {
        Ok(parsed) => parsed,
        Err(e) => return finish(&ds, Err(e)).map_err(|e| with_timeout(e, timeout)),
    };
    // a small update that only inserts or deletes data runs in place (see `inline`),
    // unless it would wait for another write or for write-time validation
    if parsed.update.data_only() && ds.store.guard().is_none() {
        let mut now = opts.clone();
        now.write.no_wait = true;
        match inline::run(|| run(&ds, &parsed, &now)) {
            Ok(Err(Error::WriterBusy)) => {}
            Ok(r) => return finish(&ds, r).map_err(|e| with_timeout(e, timeout)),
            Err(e) => return Err(e),
        }
    }
    blocking(move || finish(&ds, run(&ds, &parsed, &opts)))
        .await
        .map_err(|e| with_timeout(e, timeout))
}

/// A SPARQL Update request parsed under the options it runs with, and when the request is
/// traced, the interval the parse took.
struct Parsed {
    update: ParsedUpdate,
    span: Option<(std::time::SystemTime, std::time::SystemTime)>,
}

impl Parsed {
    fn parse(update: &str, opts: &QueryOptions) -> Result<Self, Error> {
        let t0 = sparkles_runtime::otel::start();
        let update = ParsedUpdate::parse(update, opts)?;
        let span = t0.map(|t0| (t0, std::time::SystemTime::now()));
        Ok(Self { update, span })
    }
}

/// The response to a SPARQL Update: its statistics, and the receipt when `wanted`.
fn update_response(
    ds: &Dataset,
    stats: sparkles::sparql::update::UpdateStats,
    wanted: bool,
    restricted: bool,
) -> Response {
    let receipt = stats.commit.clone().expect("update receipts");
    let report = RequestReport {
        operation: Some(Op::Update),
        rows: Some(stats.inserted + stats.deleted),
        mem_peak_bytes: Some(stats.mem_peak_bytes),
        rows_produced: Some(stats.rows_produced),
        ..Default::default()
    };
    let body = serde_json::to_value(&stats).unwrap();
    report.attach(write_response(
        ds,
        StatusCode::OK,
        Some(body),
        &receipt,
        wanted,
        restricted,
    ))
}

pub(super) async fn explain(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    let query = if method == Method::POST && ct == "application/sparql-query" {
        String::from_utf8_lossy(&body).into_owned()
    } else {
        if method == Method::POST {
            params.extend_form(&body);
        }
        params.get("query").unwrap_or_default().to_string()
    };
    let mut opts = CallerContext::for_caller(&st, &ds, &p)
        .options(&params, sparkles_runtime::auth::Endpoint::Query);
    query_reasoning(&st, &ds, &params, &mut opts)?;
    opts.aggregate_errors = aggregate_errors_param(&params)?.or(opts.aggregate_errors);
    let at = history::at_param(&params)?;
    blocking(move || {
        let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
        let seq = snap.commit;
        let (algebra, plan) = sparkles::sparql::explain(snap, &query, &opts)?;
        // the JSON value of a plan nests twice as deep as the plan, and writing and
        // dropping it recurse
        let body = sparkles::sparql::depth::with_stack(plan.depth(), move || {
            Json(json!({ "algebra": algebra, "plan": plan })).into_response()
        });
        let resp = with_commit(body, &ds, seq);
        Ok(history::history_headers(resp, resolved.as_ref(), &uri))
    })
    .await
}
