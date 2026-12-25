//! SPARQL 1.1 Protocol query, update, explain, and dataset-root dispatch handlers.

use super::*;

pub(crate) mod parse_cache;

/// A blocking parser can outlive the HTTP request. Keep the decoded body
/// reservation with its text, including form, apply and preview payloads.
pub(super) struct RequestText {
    text: String,
    _body: axum::body::Bytes,
}

impl RequestText {
    fn new(text: String, body: axum::body::Bytes) -> Self {
        Self { text, _body: body }
    }
}

impl std::ops::Deref for RequestText {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

use sparkles::sparql::update::ParsedUpdate;
use sparkles_runtime::http::dry_run::Mode as DryRunMode;

pub(super) const UPDATE_PREVIEW: &str = "application/vnd.sparkles.update-preview+json";
const UPDATE_APPLY: &str = "application/vnd.sparkles.update-apply+json";

/// What a query's options say of the materialized inferences, for the headers.
#[derive(Clone, Copy)]
pub(super) struct QueryInferences {
    /// The revision before execution, if the query included the inferred graph.
    /// A changed record cannot describe the warning for a previous read.
    revision: Option<u64>,
    /// the caller may read the inferred graph and the query's dataset can reach it
    reached: bool,
    /// the caller's grants hide part of the dataset, so no header counts its commits
    restricted: bool,
}

impl QueryInferences {
    pub(super) fn new(ds: &Dataset, opts: &QueryOptions) -> Self {
        let access = opts.graphs.as_deref();
        Self {
            revision: (!opts.default_graph_extra.is_empty())
                .then(|| ds.dataset.query_config_revision()),
            reached: read_receipt::may_read_inferences(access),
            restricted: read_receipt::restricted(access),
        }
    }

    /// The same for `query`, whose own dataset or the protocol's can leave the inferred
    /// graph out. The query has been parsed, so the parse cache answers for most.
    pub(super) fn of_query(self, ds: &Dataset, query: &str, opts: &QueryOptions) -> Self {
        let protocol = !opts.default_graph_uris.is_empty() || !opts.named_graph_uris.is_empty();
        if !self.reached
            || (self.revision.is_none() && opts.reasoning.is_none())
            || !(protocol || names_from(query))
        {
            return self;
        }
        let reached = read_receipt::query_sources(ds, query, opts)
            .is_none_or(|s| s.store_default || s.inferred_graph);
        Self { reached, ..self }
    }

    /// The dataset's reasoning revision before the query ran, when the query included
    /// the inferred graph.
    pub(super) fn revision(self) -> Option<u64> {
        self.revision
    }

    pub(super) fn headers(
        self,
        response: Response,
        ds: &Dataset,
        seq: u64,
        historical: bool,
        applied: Option<&sparkles::sparql::reasoning::Applied>,
        warning: Option<sparkles::sparql::reasoning::ReadWarning>,
    ) -> Response {
        use sparkles::sparql::reasoning::Materialization;
        let mut response = with_reasoning(response, applied);
        if !self.reached {
            return response;
        }
        if historical {
            return with_historical_stale_read(response, applied);
        }
        let Some(applied) = applied else {
            return with_inferences(response, ds, self.revision.is_some(), seq, self.restricted);
        };
        // Only the executor saw the pinned generation. Looking up freshness
        // by commit here can describe a replacement at the same position.
        if matches!(applied.materialization, Materialization::StaleRead { .. }) {
            use sparkles::sparql::reasoning::ReadWarning;
            // The executor owns the classification. The unchanged record can
            // only add a count if its UUID still matches in one guarded read.
            let value = match warning {
                Some(ReadWarning::Unknown) => header::HeaderValue::from_static("unknown"),
                Some(ReadWarning::Stale) => self
                    .revision
                    .filter(|_| !self.restricted)
                    .and_then(|revision| ds.try_reasoning_commits_since(revision, seq))
                    .and_then(|n| {
                        header::HeaderValue::from_str(&format!("stale; commits-since={n}")).ok()
                    })
                    .unwrap_or_else(|| header::HeaderValue::from_static("stale")),
                None => header::HeaderValue::from_static("stale"),
            };
            response
                .headers_mut()
                .insert(sparkles_runtime::reasoning::SPARKLES_INFERENCES, value);
        }
        response
    }
}

/// Whether the text of a query has the keyword FROM, in any case, which every query with a
/// dataset clause has unless it escapes the letters.
fn names_from(query: &str) -> bool {
    query
        .as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"from"))
}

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
    if method == Method::POST && ct == UPDATE_APPLY {
        return Err(err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "reviewed updates must be sent to the update endpoint",
        ));
    }
    if method == Method::POST && ct == UPDATE_PREVIEW {
        return Err(err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "SPARQL Update previews must be sent to the update endpoint",
        ));
    }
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
    run_query_text(
        st,
        ds,
        p,
        uri,
        headers,
        params,
        RequestText::new(query, body),
        Default::default(),
    )
    .await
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

pub(super) const SPARKLES_GRAPH_SCOPE: &str = "sparkles-graph-scope";

/// A commit does not pin the store's union setting. Bind it and the protocol
/// dataset to every result format without echoing arbitrary graph IRIs in headers.
fn graph_scope(ds: &Dataset, opts: &QueryOptions) -> header::HeaderValue {
    use sha2::{Digest, Sha256};

    let union = opts
        .union_default_graph
        .unwrap_or(ds.store.options().union_default_graph);
    let scope = if union { "union=true" } else { "union=false" };
    let lists = [
        &opts.default_graph_uris,
        &opts.named_graph_uris,
        &opts.default_graph_extra,
    ];
    let restricted = opts
        .graphs
        .as_deref()
        .filter(|view| !view.reads_everything());
    let asserted_union = opts.exclude_inferred_from_union
        && (union
            || opts
                .default_graph_uris
                .iter()
                .any(|iri| iri == sparkles::sparql::ctx::UNION_GRAPH_IRI));
    if !asserted_union && restricted.is_none() && lists.iter().all(|list| list.is_empty()) {
        return header::HeaderValue::from_static(scope);
    }
    // Frame both the lists and their elements so moving an IRI between roles
    // or splitting one IRI into two changes the digest.
    let mut hash = Sha256::new();
    for list in lists {
        hash.update((list.len() as u64).to_be_bytes());
        for iri in list {
            hash.update((iri.len() as u64).to_be_bytes());
            hash.update(iri.as_bytes());
        }
    }
    if asserted_union {
        hash.update(b"asserted-union");
    }
    // A different caller can see a different subset of the same graphs at
    // the same commit. Use the read cache keys, never the caller's credentials.
    if let Some(view) = restricted {
        let read = view.read_key();
        hash.update((read.len() as u64).to_be_bytes());
        hash.update(read.as_bytes());
        if let Some(rules) = &view.triples {
            hash.update(rules.read_key().as_bytes());
        }
    }
    let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    header::HeaderValue::from_str(&format!("{scope};graphs={digest}")).expect("ASCII graph scope")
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
    run_query_text(
        st,
        ds,
        p,
        uri,
        headers,
        params,
        RequestText::new(query, Default::default()),
        bindings,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_query_text(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    p: Principal,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    query: RequestText,
    bindings: sparkles::stored::Bindings,
) -> ApiResult {
    let io = io_profile(&params, &p)?;
    let requested = match params.get("execution") {
        None => None,
        Some("auto") => Some(sparkles::sparql::ExecutionMode::Auto),
        Some("streaming") => Some(sparkles::sparql::ExecutionMode::Streaming),
        Some(_) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "execution must be auto or streaming",
            ));
        }
    };
    let mut opts = CallerContext::for_caller(&st, &ds, &p)
        .options(&params, sparkles_runtime::auth::Endpoint::Query);
    query_reasoning(&st, &ds, &params, &mut opts)?;
    let scope = graph_scope(&ds, &opts);
    let evaluated = params.get("at").map(|_| {
        let flag = Arc::new(AtomicBool::new(false));
        opts.views = Some(sparkles::handles::views::tracked_source(
            &ds.dataset,
            flag.clone(),
        ));
        flag
    });
    opts.aggregate_errors = aggregate_errors_param(&params)?.or(opts.aggregate_errors);
    // budgets the request asked for, never above the server's
    let asked = budgets::Overrides::parse(&params)?;
    asked.apply(&mut opts);
    opts.describe = describe::request_options(&ds, &params)?;
    ds.dataset.select_describe_handler(&mut opts);
    // a SERVICE call to this server runs in process, as this caller
    self_service::install(&st, &mut opts, &p);
    // a client that disconnects drops this future: the flag stops the query at its
    // next check
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    #[cfg(test)]
    {
        *algo::probe::current().cancel.lock() = Some(cancel.clone());
    }
    let id = headers
        .get(&sparkles_runtime::obs::X_REQUEST_ID)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(sparkles_runtime::obs::new_request_id);
    let _cancel_on_drop = st.running.register(&p, &ds, id, _cancel_on_drop, &mut opts);
    let query_id = header::HeaderValue::from_str(_cancel_on_drop.id())
        .expect("validated request or server-generated query id");
    let with_scope = |mut resp: Response| {
        if evaluated
            .as_ref()
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::Acquire))
        {
            resp.headers_mut().insert(
                "sparkles-view",
                header::HeaderValue::from_static("evaluated"),
            );
        }
        resp.headers_mut().insert(SPARKLES_GRAPH_SCOPE, scope);
        resp.headers_mut().insert("sparkles-query-id", query_id);
        resp
    };
    opts.cancel = Some(cancel);
    let limit = asked.result_limit(st.limits.max_result_bytes);
    let formats = negotiation::Formats::new(&params, &headers);
    let sfmt = formats.solutions();
    if params.get("provenance").is_some() {
        if sfmt != SolutionsFormat::Json || formats.thrift() || !bindings.is_empty() {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "provenance requires SPARQL JSON and no initial bindings",
            ));
        }
        return blocking(move || live::provenance::query(&st, &ds, &query, &opts, &params, limit))
            .await
            .map(with_scope);
    }
    let thrift = formats.thrift();
    let (rfmt, native_graph) = formats.graph();
    // Only the Sparkles formats carry the plan, in the answer or in the body of an error.
    // Any other answer leaves out the plan's patterns, which a plain query would
    // otherwise name for nobody (item 180).
    opts.no_plan_patterns = sfmt != SolutionsFormat::Sparkles && !native_graph;
    // Automatic execution streams every query from its cursor and commits the response
    // once the body is known or outgrows the response buffer.
    let execution = sparkles::sparql::choose_execution(&sparkles::sparql::Consumer {
        requested,
        initial_bindings: !bindings.initial.is_empty() || !bindings.lists.is_empty(),
        ..Default::default()
    })
    .map_err(|e| err(StatusCode::BAD_REQUEST, e.message()))?;
    if execution == sparkles::sparql::ExecutionMode::Streaming {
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
                prefixes,
                io,
            },
            formats,
        )
        .await
        .map(with_scope);
    }
    let send = params.get("send").and_then(|s| s.parse::<usize>().ok());
    let prefixes = sparkles_runtime::settings::prefixes::bound(&st, &ds);
    let inferences = QueryInferences::new(&ds, &opts);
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
        inline::QuickQueries::key(&ds.name, &format!("{}\n{}", &*query, parts.join("\n")))
    };
    let quick_key = inline::QuickQueries::scoped(
        quick_key,
        ds.branch
            .as_ref()
            .map(|b| b.name.read())
            .as_deref()
            .map(String::as_str),
        (
            opts.rdfs.is_some(),
            opts.reasoning
                .as_ref()
                .map(|provider| provider.label())
                .as_deref(),
            inferences.revision().is_some(),
        ),
        (sfmt.media_type(), thrift, rfmt.media_type(), native_graph),
        send,
    );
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
    let quick = history == inline::History::Quick;
    // The first run of a text the server has not seen runs in place too when a timeout
    // bounds it, since the blocking pool costs a first request about 2 ms (see
    // `inline`). It cannot be cancelled when its client disconnects, only by its
    // timeout, and a slow run sends the text's later runs to the blocking pool.
    let first_run = history == inline::History::Unseen
        && timeout.is_some()
        && inline::first_run_in_place(&query)
        && inline::idle_for_first_run();
    let in_place = quick || first_run;
    if first_run {
        // Until a run of the text ends quick and whole, it counts as slow, so a first run
        // that fails, stops early or fails to serialize sends the next runs to the pool,
        // and so does a concurrent request for the same text.
        QUICK.record(quick_key, f64::INFINITY);
    }
    #[cfg(test)]
    let force_pool = {
        let probe = algo::probe::current();
        probe.completion.is_some() || probe.after_write.is_some()
    };
    #[cfg(not(test))]
    let force_pool = false;
    let auto_req = cursor::AutoRequest {
        timeouts: stream_timeouts(&st),
        query: query.text,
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
    };
    let resp = if in_place && !force_pool {
        inline::note_in_place(quick_key);
        cursor::run_in_place(ds.clone(), auto_req, formats).await?
    } else {
        cursor::run_auto_pool(ds.clone(), auto_req, formats, query._body).await?
    };
    Ok(with_scope(resp))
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

/// Serialize a query result with the writer selected for its response media type.
#[allow(clippy::too_many_arguments)]
pub(super) fn serialize_result(
    r: &sparkles::sparql::QueryResult,
    w: &mut LimitedWriter<stream::SwitchWriter>,
    format: results::Format,
    send: Option<usize>,
    prefixes: &std::collections::BTreeMap<String, String>,
    seq: u64,
    dataset_id: &str,
    io: Option<&sparkles::ioacct::Profile>,
    read_receipt: Option<&sparkles::read_receipt::ReadReceiptV1>,
    sent: &results::RowCount,
) -> sparkles::Result<()> {
    let prefix_list: Vec<(String, String)>;
    let mut options = results::WriteOptions::new(format, sent);
    if matches!(format, results::Format::Rdf(_) | results::Format::Jena(_)) {
        prefix_list = prefixes
            .iter()
            .map(|(p, ns)| (p.clone(), ns.clone()))
            .collect();
        options.prefixes = &prefix_list;
    } else {
        options.send = send;
        if format == results::Format::Solutions(SolutionsFormat::Sparkles) {
            options.metadata = Some(results::NativeJsonMetadata {
                commit: seq,
                dataset_id,
                io,
                read_receipt,
            });
        }
    }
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
    negotiation::native_requested(h)
}

pub(super) async fn update_endpoint(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    UpdateBody(body): UpdateBody,
) -> ApiResult {
    if st.read_only && !st.allow_dry_runs {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    let mut reviewed = None;
    #[cfg(feature = "shacl")]
    let mut focus = None;
    let mut graph = None;
    let update = match ct.as_str() {
        UPDATE_PREVIEW => {
            let preview = preview_update(&params, &body)?;
            graph = preview.graph;
            let nodes = preview.focus;
            if !nodes.is_empty() {
                #[cfg(not(feature = "shacl"))]
                return Err(err(
                    StatusCode::NOT_IMPLEMENTED,
                    "focused previews require SHACL",
                ));
                #[cfg(feature = "shacl")]
                {
                    use sparkles_runtime::auth::{Endpoint, on_branch};
                    let target = on_branch(&ds.name, &ds.branch_name());
                    if !p.can_at(&target, Endpoint::Shacl, Level::Read)
                        || p.view(&target, Endpoint::Shacl).is_some()
                        || p.view(&target, Endpoint::Update).is_some()
                    {
                        return Err(err(
                            StatusCode::FORBIDDEN,
                            "focused previews need full SHACL and update access",
                        ));
                    }
                    let prefixes = sparkles_runtime::settings::prefixes::bound(&st, &ds);
                    focus = Some(
                        nodes
                            .iter()
                            .map(|n| super::shacl::shacl_target(n, &prefixes))
                            .collect::<ApiResult<Vec<_>>>()?
                            .into(),
                    );
                }
            }
            preview.update
        }
        UPDATE_APPLY => {
            let (update, head, selected) = apply_update(&params, &headers, &body)?;
            graph = selected;
            reviewed = Some(head);
            update
        }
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
    let dry_run = if ct == UPDATE_PREVIEW {
        DryRunMode::Required
    } else {
        DryRunMode::Optional
    };
    let mut response = execute_update_with_mode(
        st,
        ds,
        p,
        params,
        headers,
        RequestText::new(update, body),
        dry_run,
        |opts| {
            #[cfg(feature = "shacl")]
            {
                opts.write.preview_focus = focus;
            }
            if let Some(graph) = graph {
                use sparkles::access::{GraphAccess, GraphRule, Graphs};
                // The overlay needs whole-graph access. Never replace a grant
                // with a broader rule. A literal '*' in an IRI is not a glob.
                if opts.write.graphs.is_some() {
                    return Err(err(
                        StatusCode::FORBIDDEN,
                        "a scoped fix requires unrestricted access",
                    ));
                }
                let mut rule = GraphRule::default();
                if graph == "default" {
                    rule.default_graph = true;
                } else {
                    if oxrdf::NamedNode::new(graph.as_str()).is_err()
                        || matches!(
                            graph.as_str(),
                            "urn:x-arq:DefaultGraph" | "urn:x-arq:UnionGraph" | INFERRED_GRAPH
                        )
                    {
                        return Err(err(
                            StatusCode::BAD_REQUEST,
                            "a fix needs one stored data graph",
                        ));
                    }
                    rule.iris.push(graph);
                }
                opts.write.graphs = Some(Arc::new(GraphAccess::graphs(
                    Graphs::All,
                    Graphs::Only(rule),
                )));
            }
            if let Some(head) = reviewed {
                head.require(&mut opts.write);
            }
            Ok(())
        },
    )
    .await?;
    if dry_run == DryRunMode::Required && response.headers().contains_key(dry_run::SPARKLES_DRY_RUN)
    {
        response.headers_mut().insert(
            "accept-post",
            header::HeaderValue::from_static(UPDATE_APPLY),
        );
    }
    Ok(response)
}

pub(super) struct ReviewedHead {
    pub(super) owner: uuid::Uuid,
    pub(super) branch: uuid::Uuid,
    pub(super) seq: u64,
}

impl ReviewedHead {
    pub(super) fn require(self, opts: &mut sparkles::guard::WriteOptions) {
        let prior = opts.precondition.take();
        opts.precondition = Some(sparkles::guard::Precondition::new(move |base| {
            if let Some(check) = &prior {
                check.check(base)?;
            }
            if (base.dataset_id, base.branch_id, base.commit) != (self.owner, self.branch, self.seq)
            {
                return Err(Error::PreconditionFailed(
                    "the reviewed dataset, branch or head changed".into(),
                ));
            }
            Ok(())
        }));
    }
}

/// Apply admits one concrete branch tag. The general HTTP list parser also
/// accepts wildcards and ignores malformed entries.
pub(super) fn reviewed_tag(headers: &HeaderMap) -> Option<(uuid::Uuid, u64)> {
    let mut values = headers.get_all(header::IF_MATCH).into_iter();
    let tag = values.next()?.to_str().ok()?;
    if values.next().is_some() || headers.contains_key(header::IF_NONE_MATCH) {
        return None;
    }
    let (branch, seq) = tag
        .strip_prefix("W/\"")?
        .strip_suffix(":ttl\"")?
        .split_once(':')?;
    let branch = branch.parse().ok()?;
    let seq = seq.parse().ok()?;
    (tag == conditional::etag(branch, seq, "ttl")).then_some((branch, seq))
}

fn apply_update(
    params: &Params,
    headers: &HeaderMap,
    body: &[u8],
) -> ApiResult<(String, ReviewedHead, Option<String>)> {
    if [
        "update",
        "query",
        "previewUpdate",
        "applyUpdate",
        "dryRun",
        "changes",
        "entailments",
    ]
    .iter()
    .any(|key| params.has(key))
        || headers.contains_key(dry_run::SPARKLES_DRY_RUN)
        || headers.contains_key("accept-datetime")
        || headers.contains_key(history::SPARKLES_AT)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "reviewed updates cannot select another operation, history or a dry run",
        ));
    }
    let (branch, seq) = reviewed_tag(headers).ok_or_else(|| {
        err(
            StatusCode::BAD_REQUEST,
            "reviewed updates require a single If-Match branch tag",
        )
    })?;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Apply {
        apply_update: String,
        #[serde(default, deserialize_with = "explicit_graph")]
        graph: Option<String>,
        dataset_id: String,
    }
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "expected a reviewed update object",
        ));
    }
    let apply: Apply = serde_json::from_slice(body).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid reviewed update: {e}"),
        )
    })?;
    let owner = apply
        .dataset_id
        .parse::<uuid::Uuid>()
        .ok()
        .filter(|id| id.to_string() == apply.dataset_id)
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "expected a canonical datasetId UUID",
            )
        })?;
    Ok((
        apply.apply_update,
        ReviewedHead { owner, branch, seq },
        apply.graph,
    ))
}

// An explicit null must not silently remove the graph restriction.
fn explicit_graph<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    <String as serde::Deserialize>::deserialize(d).map(Some)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdatePreview {
    #[serde(rename = "previewUpdate")]
    update: String,
    #[serde(default, deserialize_with = "explicit_graph")]
    graph: Option<String>,
    #[serde(default)]
    focus: Vec<String>,
}

fn preview_update(params: &Params, body: &[u8]) -> ApiResult<UpdatePreview> {
    if ["update", "query", "previewUpdate"]
        .iter()
        .any(|key| params.has(key))
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "update previews cannot have a query-string operation selector",
        ));
    }
    // Serde also accepts positional fields for a struct. This representation is an object.
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "expected an update preview object",
        ));
    }
    let preview: UpdatePreview = serde_json::from_slice(body).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid update preview: {e}"),
        )
    })?;
    if preview.update.trim().is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "'previewUpdate' must not be empty",
        ));
    }
    if preview.focus.len() > super::shacl::MAX_FOCUS_NODES {
        return Err(err(StatusCode::BAD_REQUEST, "too many preview focus nodes"));
    }
    Ok(preview)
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
    execute_update_with_mode(
        st,
        ds,
        p,
        params,
        headers,
        RequestText::new(update, Default::default()),
        DryRunMode::Optional,
        adjust,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_update_with_mode(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    p: Principal,
    params: Params,
    headers: HeaderMap,
    update: RequestText,
    dry_run: DryRunMode,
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
    opts.write =
        validation::write_options_with_dry_run(&st, &params, &headers, opts.timeout, dry_run)?;
    opts.write.graphs = opts.graphs.clone();
    opts.write.author = author(&p);
    opts.write.precondition =
        conditional::write_precondition(&headers, ds.store.dataset_id(), &Target::Dataset);
    adjust(&mut opts)?;
    // a write that names the state it expects keeps the branch name through publication
    let reviewed_source = branches::conditional_write(&ds, &mut opts.write);
    if st.read_only && opts.write.dry_run.is_none() {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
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
                .map(|stats| update_response(ds, reviewed_source, stats, wanted, restricted)),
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
    // A feed must never block a receiving thread on a durability fence. Hand its
    // source permit to the worker, which can outlive a disconnected HTTP client.
    let feed = sparkles_runtime::server_memory::feed::admit(&st, &ds, &p, &headers)?;
    // A small update is parsed here, once: the parse tells whether it only inserts or
    // deletes data, and the same parse runs in place and, when the writer is busy, on the
    // blocking pool. A larger update, and a stored update whose list bindings the parse
    // expands into each operation, is parsed on the blocking pool.
    if feed.is_some()
        || update.len() > inline::QUICK_UPDATE_BYTES
        || !opts.list_bindings.is_empty()
        || !inline::available()
    {
        return blocking(move || {
            let _feed = feed;
            let parsed = Parsed::parse(&update, &opts);
            drop(update);
            let r = parsed.and_then(|parsed| run(&ds, &parsed, &opts));
            finish(&ds, r)
        })
        .await
        .map_err(|e| with_timeout(e, timeout));
    }
    let parsed = match Parsed::parse(&update, &opts) {
        Ok(parsed) => parsed,
        Err(e) => return finish(&ds, Err(e)).map_err(|e| with_timeout(e, timeout)),
    };
    drop(update);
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
    source: Option<branches::ServingSource>,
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
    report.attach(conditional_write_response(
        ds,
        source,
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
    let query = RequestText::new(query, body);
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
