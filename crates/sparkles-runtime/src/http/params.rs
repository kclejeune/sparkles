//! Query parameters, content negotiation, timeouts, and request options.

use super::*;

#[derive(Clone, Default, Debug)]
pub struct Params(pub Vec<(String, String)>);

impl Params {
    /// No parameters, for a route whose options come from the server alone.
    pub fn empty() -> Params {
        Params(Vec::new())
    }

    pub fn from_query(uri: &Uri) -> Params {
        Params(
            uri.query()
                .map(|q| form_urlencoded::parse(q.as_bytes()).into_owned().collect())
                .unwrap_or_default(),
        )
    }
    pub fn extend_form(&mut self, body: &[u8]) {
        self.0.extend(form_urlencoded::parse(body).into_owned());
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
    pub fn has(&self, k: &str) -> bool {
        self.0.iter().any(|(a, _)| a == k)
    }
    pub fn all(&self, k: &str) -> Vec<String> {
        self.0
            .iter()
            .filter(|(a, _)| a == k)
            .map(|(_, v)| v.clone())
            .collect()
    }
}

pub fn content_type(h: &HeaderMap) -> String {
    h.get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Pick the best offer for an Accept header (q-values, wildcards).
pub fn negotiate(accept: &str, offers: &[&str]) -> Option<usize> {
    let mut best: Option<(f32, usize, usize)> = None; // (q, specificity, offer)
    for part in accept.split(',') {
        let mut it = part.split(';');
        let mt = it.next().unwrap_or("").trim().to_ascii_lowercase();
        let mut q = 1.0f32;
        for p in it {
            if let Some(v) = p.trim().strip_prefix("q=") {
                q = v.parse().unwrap_or(1.0);
            }
        }
        if q <= 0.0 {
            continue;
        }
        for (i, o) in offers.iter().enumerate() {
            let spec = if mt == *o {
                2
            } else if mt == "*/*" || (mt.ends_with("/*") && o.starts_with(&mt[..mt.len() - 1])) {
                0
            } else {
                continue;
            };
            let cand = (q, spec, i);
            if best.is_none_or(|b| {
                (cand.0, cand.1) > (b.0, b.1) || ((cand.0, cand.1) == (b.0, b.1) && cand.2 < b.2)
            }) {
                best = Some(cand);
            }
        }
    }
    best.map(|b| b.2)
}

/// The SELECT and ASK result formats offered, in order of preference. The last one,
/// Jena's SPARQL Results Thrift, is written for SELECT only ([`results_thrift`]).
const SOLUTION_OFFERS: [&str; 8] = [
    "application/sparql-results+json",
    "application/x-sparkles+json",
    "application/sparql-results+xml",
    "text/csv",
    "text/tab-separated-values",
    "application/json",
    "application/xml",
    jena_formats::RESULTS_THRIFT,
];

/// The response format parameter: `format`, or Fuseki's `output` or `results`.
pub fn format_param(params: &Params) -> Option<&str> {
    params
        .get("format")
        .or_else(|| params.get("output"))
        .or_else(|| params.get("results"))
}

pub fn solutions_format(params: &Params, headers: &HeaderMap) -> SolutionsFormat {
    // Fuseki's short name `sparql` is the XML format
    let named = format_param(params)
        .map(|f| {
            if f.eq_ignore_ascii_case("sparql") {
                "xml"
            } else {
                f
            }
        })
        .and_then(SolutionsFormat::from_name);
    if let Some(f) = named {
        return f;
    }
    match negotiate(accept_header(headers), &SOLUTION_OFFERS) {
        Some(1) => SolutionsFormat::Sparkles,
        Some(2) | Some(6) => SolutionsFormat::Xml,
        Some(3) => SolutionsFormat::Csv,
        Some(4) => SolutionsFormat::Tsv,
        _ => SolutionsFormat::Json,
    }
}

/// Whether SELECT results go out in SPARQL Results Thrift (`format=thrift`, or the
/// `Accept` header prefers it): what `RDFConnectionFuseki` asks for.
pub fn results_thrift(params: &Params, headers: &HeaderMap) -> bool {
    match format_param(params) {
        Some(f) => f == "thrift" || f == jena_formats::RESULTS_THRIFT,
        None => negotiate(accept_header(headers), &SOLUTION_OFFERS) == Some(7),
    }
}

fn accept_header(headers: &HeaderMap) -> &str {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("*/*")
}

/// The RDF syntax of a response: one oxrdfio writes, or one of Jena's
/// ([`jena_formats`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OutFormat {
    Rdf(RdfFormat),
    Jena(jena_formats::JenaFormat),
}

impl OutFormat {
    pub fn format(self) -> results::Format {
        match self {
            OutFormat::Rdf(f) => results::Format::Rdf(f),
            OutFormat::Jena(j) => results::Format::Jena(j),
        }
    }

    pub fn file_extension(self) -> &'static str {
        match self {
            OutFormat::Rdf(f) => f.file_extension(),
            OutFormat::Jena(j) => j.file_extension(),
        }
    }

    pub fn media_type(self) -> &'static str {
        match self {
            OutFormat::Rdf(f) => results::rdf_media_type(f),
            OutFormat::Jena(j) => j.media_type(),
        }
    }
}

pub fn rdf_format(params: &Params, headers: &HeaderMap, quads: bool) -> OutFormat {
    use jena_formats::JenaFormat;
    if let Some(f) = format_param(params) {
        // Fuseki's short names for graphs, then Sparkles' and the media types
        let f = match f.to_ascii_lowercase().as_str() {
            "json" => "jsonld".to_string(),
            "text" => "turtle".to_string(),
            "n-quads" => "nquads".to_string(),
            other => other.to_string(),
        };
        if let Some(f) = results::rdf_format_from_name(&f) {
            return OutFormat::Rdf(f);
        }
        if let Some(j) = JenaFormat::from_media_type(&f) {
            return OutFormat::Jena(j);
        }
        match f.as_str() {
            "thrift" | "rdf-thrift" => return OutFormat::Jena(JenaFormat::Thrift),
            "protobuf" | "rdf-protobuf" => return OutFormat::Jena(JenaFormat::Protobuf),
            "json-rdf" | "rdfjson" | "rdf-json" if !quads => {
                return OutFormat::Jena(JenaFormat::RdfJson);
            }
            "trix" => return OutFormat::Jena(JenaFormat::TriX),
            _ => {}
        }
    }
    let offers: &[&str] = if quads {
        &[
            "application/trig",
            "application/n-quads",
            "application/ld+json",
            "text/plain",
            "application/rdf+thrift",
            "application/rdf+protobuf",
            "application/trix+xml",
            "application/trix",
        ]
    } else {
        &[
            "text/turtle",
            "application/n-triples",
            "application/ld+json",
            "application/rdf+xml",
            "application/trig",
            "application/n-quads",
            "text/plain",
            "application/rdf+thrift",
            "application/rdf+protobuf",
            "application/rdf+json",
            "application/trix+xml",
            "application/trix",
        ]
    };
    let picked = negotiate(accept_header(headers), offers).map(|i| offers[i]);
    if let Some(j) = picked.and_then(JenaFormat::from_media_type) {
        return OutFormat::Jena(j);
    }
    OutFormat::Rdf(
        picked
            .and_then(results::rdf_format_from_name)
            .unwrap_or(if quads {
                RdfFormat::TriG
            } else {
                RdfFormat::Turtle
            }),
    )
}

pub fn truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "" | "true" | "1" | "yes" | "on"
    )
}

/// A positive `timeout` parameter in seconds (others are ignored).
fn timeout_secs(params: &Params) -> Option<Duration> {
    params
        .get("timeout")
        .and_then(|t| t.parse::<f64>().ok())
        .filter(|t| t.is_finite() && *t > 0.0)
        .and_then(|t| Duration::try_from_secs_f64(t).ok())
}

/// The `timeout` parameter of a query, capped at `--max-timeout`, else the server's
/// default.
pub fn timeout_param(st: &AppState, params: &Params) -> Duration {
    timeout_secs(params)
        .map(|t| st.limits.cap_timeout(t, Some(st.default_timeout)))
        .unwrap_or(st.default_timeout)
}

/// The deadline of a request that counts its `timeout` from its arrival, so that the time
/// it waits for admission is part of it. [`crate::obs::observe`] puts it in the request.
#[derive(Clone, Copy, Debug)]
pub struct RequestDeadline {
    pub timeout: Duration,
    /// `None` when the timeout is too long to add to the clock
    pub at: Option<std::time::Instant>,
}

impl RequestDeadline {
    /// The deadline of a request that arrives now, for the routes that have one.
    pub(crate) fn of(st: &AppState, route: Option<&str>, uri: &Uri) -> Option<RequestDeadline> {
        if route != Some("/api/v1/datasets/{ds}/archive") {
            return None;
        }
        let timeout = timeout_param(st, &Params::from_query(uri));
        let at = std::time::Instant::now().checked_add(timeout);
        Some(RequestDeadline { timeout, at })
    }
}

/// The `timeout` parameter of an update, capped at `--max-timeout`, else the server's
/// update timeout (none by default).
pub fn update_timeout(st: &AppState, params: &Params) -> Option<Duration> {
    timeout_secs(params)
        .map(|t| st.limits.cap_timeout(t, st.limits.update_timeout))
        .or(st.limits.update_timeout)
}

/// A streamed response body that holds its request's cancel guard, so that the
/// producer keeps running while the body is read and stops once the body is dropped.
pub struct CancelBody<G = CancelOnDrop> {
    pub inner: axum::body::Body,
    pub _cancel: G,
}

impl<G: Unpin> http_body::Body for CancelBody<G> {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::pin::Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// A cancellation flag and the guard that sets it when dropped: kept in a handler's
/// future, it stops the engine work of a request whose client disconnected.
pub fn cancel_on_drop() -> (Arc<AtomicBool>, CancelOnDrop) {
    let cancel = Arc::new(AtomicBool::new(false));
    (cancel.clone(), CancelOnDrop(cancel))
}

/// Options of a Graph Store write or an upload: write-time validation, the `timeout`
/// parameter (capped at `--max-timeout`, else `--update-timeout`), and cancellation
/// when the client disconnects (keep the returned guard in the handler's future). The
/// deadline starts with [`WriteDeadline::start`], once the body has been received.
pub fn body_write_options(
    st: &AppState,
    params: &Params,
    headers: &HeaderMap,
    p: Option<&Principal>,
) -> ApiResult<(WriteDeadline, CancelOnDrop)> {
    let timeout = update_timeout(st, params);
    let mut opts = validation::write_options(st, params, headers, None)?;
    opts.author = p.and_then(author);
    let (cancel, guard) = cancel_on_drop();
    opts.cancel = Some(cancel);
    Ok((WriteDeadline { opts, timeout }, guard))
}

pub fn dataset_write_precondition(
    headers: &HeaderMap,
    id: sparkles::commit::DatasetId,
) -> Option<sparkles::guard::Precondition> {
    conditional::write_precondition(headers, id, &Target::Dataset)
}

/// The author a write records in the change log: the authenticated caller (its
/// owner's identity for a minted token), none when authentication is off.
pub fn author(p: &Principal) -> Option<Arc<str>> {
    use crate::auth::Kind;
    if let Some(o) = &p.info.owner {
        return Some(o.log_name().into());
    }
    match p.kind {
        Kind::Local | Kind::Anonymous => None,
        k => Some(format!("{}:{}", k.as_str(), p.name).into()),
    }
}

/// Write options whose deadline is not set yet (see [`body_write_options`]).
pub struct WriteDeadline {
    pub opts: sparkles::guard::WriteOptions,
    timeout: Option<Duration>,
}

impl WriteDeadline {
    pub fn start(mut self) -> (sparkles::guard::WriteOptions, Option<Duration>) {
        self.opts.deadline = self.timeout.map(|t| std::time::Instant::now() + t);
        (self.opts, self.timeout)
    }
}

/// A `408` names the timeout that applied (`timeoutSeconds`).
pub fn with_timeout(mut e: ApiError, timeout: Option<Duration>) -> ApiError {
    if e.0 == StatusCode::REQUEST_TIMEOUT
        && let (Some(t), Some(o)) = (timeout, e.1.as_object_mut())
    {
        o.insert("timeoutSeconds".into(), t.as_secs_f64().into());
    }
    e
}

/// The options of a query request (see [`caller::request_options`]).
pub fn query_options(st: &AppState, ds: &Dataset, params: &Params) -> QueryOptions {
    caller::request_options(st, ds, params)
}

#[cfg(any(test, feature = "failpoints"))]
pub fn query_options_for_test(
    st: &AppState,
    ds: &Dataset,
) -> (QueryOptions, crate::state::running::Registration) {
    let params = Params(Vec::new());
    let mut options = query_options(st, ds, &params);
    let (cancel, guard) = cancel_on_drop();
    options.cancel = Some(cancel);
    let guard = st.running.register(
        &crate::auth::Principal::local(),
        ds,
        crate::obs::new_request_id(),
        guard,
        &mut options,
    );
    (options, guard)
}

/// The reasoning mode a request's `reasoning` parameter names. An unknown value reads
/// the dataset's materialized inferences, `false` reads the asserted data alone, and an
/// absent value is the dataset's query-time default (spec F17 §2.2), which is
/// materialized reasoning unless the dataset sets one.
pub fn reasoning_mode(ds: &Dataset, params: &Params) -> sparkles::reasoning::ReasoningMode {
    match params.get("reasoning") {
        Some(v) => sparkles::reasoning::ReasoningMode::from_param(Some(v)),
        None => ds.dataset.default_reasoning_mode(),
    }
}

/// The reading of errors in aggregates a request's `aggregate-errors` parameter names
/// (`jena`, `sparkles` or `spec`), `None` without one; any other value is refused.
pub fn aggregate_errors_param(
    params: &Params,
) -> ApiResult<Option<sparkles::sparql::AggregateErrors>> {
    params
        .get("aggregate-errors")
        .map(|v| {
            v.parse().map_err(|_| {
                err(
                    StatusCode::BAD_REQUEST,
                    "aggregate-errors must be jena, sparkles or spec",
                )
            })
        })
        .transpose()
}

/// Query-time reasoning a query asks for with `reasoning=demand` or `reasoning=auto`
/// (spec F17 §2.1): the reasoner of the dataset, with the profile `reasoningProfile`
/// names, else the dataset's query-time setting's or the last materialization's, and at
/// most `maxDerived` derived facts, else the setting's budget, never more than the
/// server's `--reason-max-derived`.
pub fn query_reasoning(
    st: &AppState,
    ds: &Dataset,
    params: &Params,
    opts: &mut QueryOptions,
) -> ApiResult<()> {
    let mode = reasoning_mode(ds, params);
    if mode.demand().is_none() {
        return Ok(());
    }
    let max = match params.get("maxDerived") {
        None => None,
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n > 0 => Some(n),
            _ => {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "maxDerived must be a positive integer",
                ));
            }
        },
    };
    let view = demand_view(st, ds, mode, params.get("reasoningProfile"), max)?;
    if let Some(view) = view {
        view.apply(opts);
    }
    Ok(())
}

/// The inferred data of a demand or auto `mode` (spec F17 §2.1), which the SPARQL
/// endpoints and the MCP query tools share: the reasoner of the dataset, with the
/// profile `profile` names, else the dataset's query-time setting's or the last
/// materialization's, and at most `max_derived` derived facts, else the setting's
/// budget, never more than the server's `--reason-max-derived`. `None` for the other
/// modes, which the caller's options already read.
pub fn demand_view(
    st: &AppState,
    ds: &Dataset,
    mode: sparkles::reasoning::ReasoningMode,
    profile: Option<&str>,
    max_derived: Option<usize>,
) -> ApiResult<Option<sparkles::reasoning::InferenceView>> {
    if mode.demand().is_none() {
        return Ok(None);
    }
    #[cfg(feature = "reasoning")]
    {
        use sparkles::reasoning::ReasoningMode;
        let profile_request = match profile {
            None => None,
            Some(p) => Some(
                p.parse::<sparkles_reasoner::ProfileRequest>()
                    .map_err(|e| {
                        err_code(StatusCode::BAD_REQUEST, "reasoning-profile", e.to_string())
                    })?,
            ),
        };
        let setting_max = ds
            .dataset
            .query_reasoning()
            .and_then(|s| s.budget.max_derived);
        let max = match max_derived {
            None => setting_max.map_or(st.reason_max_derived, |n| n.min(st.reason_max_derived)),
            Some(n) => n.min(st.reason_max_derived),
        };
        let demand = sparkles::reasoning::Demand {
            profile: None,
            max_derived: Some(max),
        };
        let mode = match mode {
            ReasoningMode::Auto(_) => ReasoningMode::Auto(demand),
            _ => ReasoningMode::Demand(demand),
        };
        Ok(Some(ds.dataset.inference_view_with_profile_request(
            mode,
            profile_request,
        )?))
    }
    #[cfg(not(feature = "reasoning"))]
    {
        let _ = (st, ds, profile, max_derived);
        Err(err(
            StatusCode::NOT_IMPLEMENTED,
            "built without the `reasoning` feature",
        ))
    }
}

/// Add `Sparkles-Reasoning` to the response of a query that derived facts on demand.
pub fn with_reasoning(
    mut r: Response,
    applied: Option<&sparkles::sparql::reasoning::Applied>,
) -> Response {
    if let Some(a) = applied
        && let Some(h) = a.header()
        && let Ok(v) = header::HeaderValue::from_str(&h)
    {
        r.headers_mut().insert(SPARKLES_REASONING, v);
    }
    r
}

/// The response header that says what query-time reasoning derived (spec F17 §2.3).
pub const SPARKLES_REASONING: header::HeaderName =
    header::HeaderName::from_static("sparkles-reasoning");

#[cfg(test)]
mod tests {
    use super::negotiate;
    #[test]
    fn content_negotiation() {
        let offers = [
            "application/sparql-results+json",
            "text/csv",
            "application/sparql-results+xml",
        ];
        assert_eq!(negotiate("text/csv", &offers), Some(1));
        assert_eq!(negotiate("*/*", &offers), Some(0));
        assert_eq!(
            negotiate("text/csv;q=0.5, application/sparql-results+xml", &offers),
            Some(2)
        );
        assert_eq!(negotiate("text/*", &offers), Some(1));
        assert_eq!(negotiate("image/png", &offers), None);
    }
}
