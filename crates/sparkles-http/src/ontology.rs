//! The OWL 2 ontology of a dataset over HTTP (spec F21 §2.4): the summary
//! `GET /api/v1/datasets/{ds}/ontology`, the axioms `GET /api/v1/datasets/{ds}/ontology/axioms`, the entities
//! `GET /api/v1/datasets/{ds}/ontology/entities` and `GET /api/v1/datasets/{ds}/ontology/entity`, the removal of an
//! entity `DELETE /api/v1/datasets/{ds}/ontology/entity`, the profile checks
//! `POST /api/v1/datasets/{ds}/ontology/check`, edits `POST /api/v1/datasets/{ds}/ontology/axioms` and the diff of
//! the axioms of two commits `GET /api/v1/datasets/{ds}/ontology/diff`, the OWL 2 EL
//! classification `POST /api/v1/datasets/{ds}/ontology/classify` (spec F24), the entity search
//! `GET /api/v1/datasets/{ds}/ontology/search` (item 616), the locality modules
//! `POST /api/v1/datasets/{ds}/ontology/module` (item 1731), the closed-world SHACL shapes of the axioms
//! `POST /api/v1/datasets/{ds}/ontology/guards` (item 1330), and the Manchester reader
//! `POST /api/v1/datasets/{ds}/ontology/parse` and DL queries `POST /api/v1/datasets/{ds}/ontology/dl-query`
//! (spec U12). The library
//! reads, checks and edits (`sparkles::handles::ontology`); these handlers parse the
//! request and apply the caller's grants through [`CallerContext`].
//!
//! Every route reads the graphs `graph` names (the default graph when none), with the
//! imports that resolve to graphs of the dataset unless `imports` is false, in the
//! `mode` asked for (lenient by default). The summary carries an entity tag that names
//! its commit, which an edit's `If-Match` can name.

use super::*;
use sparkles::handles::ontology::classify::ClassifyRequest;
use sparkles::handles::ontology::{self as onto, CheckRequest, EditRequest, OntologyRequest};
use sparkles::owl::{self, Axiom, ofn::Renderer, profiles::Profile};
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use sparkles_runtime::auth::Endpoint;

pub use onto::wire::{
    AxiomQuery, ClassifyQuery, DEFAULT_LIMIT, MAX_LIMIT, SummaryView, axiom_page, check_body,
    classify_body, diff_body, diff_lines, edit_body, edit_body_bounded, expansion_of, head_body,
    mentioned, page_body, summary_body,
};

fn bad(m: impl Into<String>) -> ApiError {
    err_code(StatusCode::BAD_REQUEST, "invalid-request", m)
}

fn graph_ref(s: &str) -> ApiResult<GraphRef> {
    GraphRef::parse(s.trim_start_matches('<').trim_end_matches('>')).map_err(bad)
}

fn imports_of(v: &str) -> ApiResult<ImportMode> {
    match v {
        "true" | "dataset" => Ok(ImportMode::Dataset),
        "false" | "none" => Ok(ImportMode::None),
        "fetch" => Ok(ImportMode::Fetch),
        v => Err(bad(format!(
            "imports must be true, false or fetch, not '{v}'"
        ))),
    }
}

fn mode_of(v: &str) -> ApiResult<owl::Mode> {
    owl::Mode::parse(v).ok_or_else(|| bad(format!("mode must be lenient or strict, not '{v}'")))
}

mod imports;
pub use imports::targets as import_targets;
pub(super) use imports::{
    catalog as imports_catalog, fetch as imports_fetch, get_map as imports_get,
    patch_map as imports_patch,
};

/// Resolve an entity or `about` argument: an explicitly angle-bracketed `<IRI>` is
/// preserved verbatim after stripping `<` and `>`, while a bare `prefix:local` token
/// (without `://`) is expanded against `prefixes` when the prefix is defined.
pub fn expand_iri_arg(raw: &str, prefixes: &std::collections::BTreeMap<String, String>) -> String {
    if let Some(inner) = raw.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        return inner.to_string();
    }
    raw.split_once(':')
        .and_then(|(p, l)| prefixes.get(p).map(|ns| format!("{ns}{l}")))
        .filter(|_| !raw.contains("://"))
        .unwrap_or_else(|| raw.to_string())
}

/// Format an [`onto::Inferences`] option for the `Sparkles-Inferences` header on
/// non-JSON ontology document responses when `inferences=true` was requested.
fn inferences_header_value(inf: Option<&onto::Inferences>) -> String {
    let Some(i) = inf else {
        return "none".to_string();
    };
    let status = match i.stale {
        Some(false) => "fresh",
        Some(true) => "stale",
        None => "unknown",
    };
    let mut s = format!("{status}; profile={}", i.profile);
    if i.stale == Some(true)
        && let Some(n) = i.commits_since
    {
        s.push_str(&format!("; commits-since={n}"));
    }
    if let Some(r) = i.reason.as_deref().filter(|r| !r.is_empty()) {
        let clean: String = r
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        s.push_str(&format!("; reason={clean}"));
    }
    s
}
mod patterns;
pub(super) use patterns::{apply as patterns_apply, preview as patterns_preview};
pub mod coedit;
pub(super) use coedit::{
    presence_delete as coedit_presence_delete, presence_get as coedit_presence_get,
    presence_post as coedit_presence_post, stream as coedit_stream,
};

/// The write options and outbound policy of a read with `imports=fetch`, which fetches
/// the imports that resolve to no graph before it reads (roadmap item 559), with the
/// guard that cancels the fetch when the client goes away, or `None` for a read that
/// fetches nothing. The policy is the update endpoint's, as for the explicit fetch.
fn read_fetch(
    st: &AppState,
    ds: &Arc<Dataset>,
    p: &Principal,
    req: &OntologyRequest,
    params: &Params,
    headers: &HeaderMap,
) -> ApiResult<Option<(imports::ReadFetchOptions, CancelOnDrop)>> {
    if req.imports != ImportMode::Fetch {
        return Ok(None);
    }
    imports::check_read_fetch(st, ds, p, req)?;
    let (wopts, guard) = body_write_options(st, params, headers, Some(p))?;
    let (mut wopts, _) = wopts.start();
    if wopts.message.is_none() {
        wopts.message = Some("Fetch the imports of an ontology read".into());
    }
    let outbound = CallerContext::for_caller(st, ds, p)
        .options(params, Endpoint::Update)
        .outbound;
    let cancel = guard.0.clone();
    // the read's `If-Match` and `If-None-Match` hold of the dataset as of a write's do,
    // so a stale tag refuses the read before anything is fetched or committed
    let precondition =
        conditional::write_precondition(headers, ds.store.dataset_id(), &Target::Dataset);
    Ok(Some((
        imports::ReadFetchOptions {
            wopts,
            outbound,
            cancel,
            precondition,
        },
        guard,
    )))
}

/// Keep the client cancellation guard on the async side of blocking work.
/// Validate page selectors against the effective post-fetch dataset scope.
fn fetching_read(
    st: &AppState,
    ds: &Arc<Dataset>,
    p: &Principal,
    method: &axum::http::Method,
    params: &Params,
    headers: &HeaderMap,
) -> ApiResult<(
    OntologyRequest,
    Option<imports::ReadFetchOptions>,
    Option<CancelOnDrop>,
)> {
    let mut req = request_of(st, ds, params)?;
    if *method == axum::http::Method::HEAD && req.imports == ImportMode::Fetch {
        return Err(bad(
            "imports=fetch requires GET and writes the dataset head",
        ));
    }
    let (fetch, guard) = read_fetch(st, ds, p, &req, params, headers)?.unzip();
    if fetch.is_some() {
        if params.get("sourceId").is_some() {
            return Err(bad(
                "fetching imports cannot continue a pinned browser read",
            ));
        }
        req.imports = ImportMode::Dataset;
    }
    Ok((req, fetch, guard))
}

fn prepare_read(
    st: &AppState,
    ds: &Arc<Dataset>,
    req: &mut OntologyRequest,
    fetch: Option<&imports::ReadFetchOptions>,
    mut opts: sparkles::sparql::QueryOptions,
) -> ApiResult<(sparkles::sparql::QueryOptions, Option<imports::ReadFetch>)> {
    if let Some(f) = fetch {
        opts.cancel = Some(f.cancel.clone());
    }
    let opts = ds
        .dataset
        .ontology()
        .anchored(&opts)
        .map_err(ontology_error)?;
    let report = fetch
        .map(|f| imports::fetch_for_read(st, ds, req, f, &opts))
        .transpose()?;
    Ok((opts, report))
}

fn dataset_only(req: OntologyRequest) -> ApiResult<OntologyRequest> {
    if req.imports == ImportMode::Fetch {
        return Err(bad("this operation does not fetch ontology imports"));
    }
    Ok(req)
}

/// The ontology the query parameters name, with the import map and the vocabulary
/// resources its imports may resolve through (spec U12, import resolution).
fn request_of(st: &AppState, ds: &Arc<Dataset>, params: &Params) -> ApiResult<OntologyRequest> {
    let mut req = request_params(params)?;
    req.import_targets = imports::targets(st, ds);
    Ok(req)
}

/// The format member of an entity tag of a read of `req`: `base`, followed by the digest
/// of the import targets when the read follows imports and has targets, so that a change
/// of the map or of the vocabulary resources changes the tag.
fn tag_format(base: &str, req: &OntologyRequest) -> String {
    if req.imports == ImportMode::None || req.import_targets.is_empty() {
        base.to_string()
    } else {
        format!("{base}.{:016x}", req.import_targets.digest())
    }
}

/// The ontology the query parameters name, without import targets.
fn request_params(params: &Params) -> ApiResult<OntologyRequest> {
    let mut req = OntologyRequest::default();
    let graphs = params.all("graph");
    if !graphs.is_empty() {
        req.graphs = graphs
            .iter()
            .map(|g| graph_ref(g))
            .collect::<ApiResult<_>>()?;
    }
    if let Some(v) = params.get("imports") {
        req.imports = imports_of(v)?;
    }
    if let Some(v) = params.get("mode") {
        req.mode = mode_of(v)?;
    }
    req.at = history::at_param(params)?;
    if let Some(v) = params.get("inferences") {
        req.inferences = truthy(v);
    }
    Ok(req)
}

/// The members of a body that name the ontology: `graph` (a string or a list),
/// `imports` and `mode`, over what the query parameters say.
fn request_body(
    o: &serde_json::Map<String, J>,
    mut req: OntologyRequest,
) -> ApiResult<OntologyRequest> {
    match o.get("graph") {
        None | Some(J::Null) => {}
        Some(J::String(g)) => req.graphs = vec![graph_ref(g)?],
        Some(J::Array(a)) => {
            req.graphs = a
                .iter()
                .map(|g| {
                    g.as_str()
                        .ok_or_else(|| bad("graph: a string or a list of strings"))
                        .and_then(graph_ref)
                })
                .collect::<ApiResult<_>>()?;
        }
        Some(_) => return Err(bad("graph: a string or a list of strings")),
    }
    match o.get("imports") {
        None | Some(J::Null) => {}
        Some(J::Bool(b)) => {
            req.imports = if *b {
                ImportMode::Dataset
            } else {
                ImportMode::None
            }
        }
        Some(J::String(s)) => req.imports = imports_of(s)?,
        Some(_) => return Err(bad("imports: true or false")),
    }
    match o.get("mode") {
        None | Some(J::Null) => {}
        Some(J::String(s)) => req.mode = mode_of(s)?,
        Some(_) => return Err(bad("mode: lenient or strict")),
    }
    match o.get("inferences") {
        None | Some(J::Null) => {}
        Some(J::Bool(b)) => req.inferences = *b,
        Some(_) => return Err(bad("inferences: true or false")),
    }
    Ok(req)
}

fn body_object(bytes: &[u8], allowed: &[&str]) -> ApiResult<serde_json::Map<String, J>> {
    let j: J = if bytes.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(bytes).map_err(|e| bad(format!("invalid JSON: {e}")))?
    };
    let J::Object(o) = j else {
        return Err(bad("the body is a JSON object"));
    };
    if let Some(k) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(bad(format!("unknown member '{k}': {}", allowed.join(", "))));
    }
    Ok(o)
}

fn classify_object(
    bytes: &[u8],
    query_projection: bool,
    allowed: &[&str],
) -> ApiResult<serde_json::Map<String, J>> {
    let empty = b"{}";
    let bytes = if bytes.iter().all(u8::is_ascii_whitespace) {
        &empty[..]
    } else {
        bytes
    };
    let value = if query_projection {
        onto::wire::decode_strict_arguments(bytes)
    } else {
        onto::wire::decode_arguments("classify", bytes)
    }
    .map_err(ontology_error)?;
    let J::Object(object) = value else {
        return Err(bad("the body is a JSON object"));
    };
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(bad(format!("unknown member '{key}'")));
    }
    Ok(object)
}

fn renderer(ds: &Dataset) -> Renderer {
    Renderer::new(ds.store.prefixes())
}

/// The library error of a request, with `invalid-axiom` for an axiom the forward
/// mapping cannot write.
fn ontology_error(e: Error) -> ApiError {
    match e {
        Error::Invalid(m) if m.contains("operands") || m.contains("anonymous individual") => {
            err_code(StatusCode::BAD_REQUEST, "invalid-axiom", m)
        }
        e => e.into(),
    }
}

/// `GET /api/v1/datasets/{ds}/ontology`: the header, the counts of entities and axioms, the graphs
/// read and the unmapped triples. `view=head` answers the header, the entity counts, the
/// graphs and the imports alone, from bounded reads (roadmap item 735).
pub(super) async fn summary(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let mut req = request_of(&st, &ds, &params)?;
    // a HEAD answers what a GET would without its body, and never writes
    if method == axum::http::Method::HEAD && req.imports == ImportMode::Fetch {
        return Err(bad(
            "imports=fetch fetches and commits the missing imports: send it with GET, not HEAD",
        ));
    }
    let fetch = read_fetch(&st, &ds, &p, &req, &params, &headers)?;
    let metrics = match params.get("metrics") {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err(bad("metrics must be true or false")),
    };
    let view = onto::wire::summary_view(params.get("view")).map_err(ontology_error)?;
    if view == SummaryView::Diagram && (metrics || fetch.is_some()) {
        return Err(bad("diagram refuses metrics and imports=fetch"));
    }
    if view == SummaryView::Head && metrics {
        return Err(bad("metrics needs the full view"));
    }
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    let (fetch, _cancel_on_drop) = fetch.unzip();
    // a read that fetches stops with its fetches when the client goes away
    if let Some(f) = &fetch {
        opts.cancel.get_or_insert_with(|| f.cancel.clone());
    }
    blocking(move || {
        // one deadline for the read and everything after it
        let opts = ds
            .dataset
            .ontology()
            .anchored(&opts)
            .map_err(ontology_error)?;
        let fetched = match &fetch {
            Some(f) => Some(imports::fetch_for_read(&st, &ds, &mut req, f, &opts)?),
            None => None,
        };
        if view == SummaryView::Head {
            let h = ds
                .dataset
                .ontology()
                .head(&req, &opts)
                .map_err(ontology_error)?;
            let mut j = head_body(&ds.name, &h, &req, &renderer(&ds));
            let seq = h.commit;
            if let Some(f) = &fetched {
                f.annotate(&mut j);
                return Ok(with_commit(Json(j).into_response(), &ds, seq));
            }
            let tag = conditional::etag(ds.store.dataset_id(), seq, &tag_format("owl-head", &req));
            let resp = match conditional::check_read(&headers, ds.store.dataset_id(), seq, &tag)? {
                conditional::ReadOutcome::NotModified => conditional::not_modified(&tag),
                conditional::ReadOutcome::Send => {
                    conditional::with_etag(Json(j).into_response(), &tag, false)
                }
            };
            return Ok(with_commit(resp, &ds, seq));
        }
        let o = ds
            .dataset
            .ontology()
            .open(&req, &opts)
            .map_err(ontology_error)?;
        if view == SummaryView::Diagram {
            let j = onto::wire::diagram_body(&ds.name, &o, &req, &opts).map_err(ontology_error)?;
            return Ok(with_commit(Json(j).into_response(), &ds, o.snapshot.commit));
        }
        let mut j = summary_body(&ds.name, &o, &req, &renderer(&ds));
        if metrics {
            j["metrics"] = onto::metrics::body(&ds.name, &o, &req, &renderer(&ds), &opts)
                .map_err(ontology_error)?;
        }
        let seq = o.snapshot.commit;
        if let Some(f) = &fetched {
            // a fetching read writes, so it answers in full and is not cached
            f.annotate(&mut j);
            return Ok(with_commit(Json(j).into_response(), &ds, seq));
        }
        let tag = conditional::etag(
            ds.store.dataset_id(),
            seq,
            &tag_format(if metrics { "owl-metrics" } else { "owl" }, &req),
        );
        let resp = match conditional::check_read(&headers, ds.store.dataset_id(), seq, &tag)? {
            conditional::ReadOutcome::NotModified => conditional::not_modified(&tag),
            conditional::ReadOutcome::Send => {
                conditional::with_etag(Json(j).into_response(), &tag, false)
            }
        };
        Ok(with_commit(resp, &ds, seq))
    })
    .await
}

/// `GET /api/v1/datasets/{ds}/ontology/axioms`: the axioms with a type in `type` and mentioning
/// `about`, one page at a time (`limit`, `offset`), as JSON or as a functional-style
/// document (`format=ofn`). `assertions=true` adds the assertions the store holds.
pub(super) async fn axioms(
    st: St,
    name: Path<String>,
    p: Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let kept = kept_requested(&uri);
    let answer = axioms_read(st, name, p, method, uri, headers).await;
    if kept { no_store(answer) } else { answer }
}

async fn axioms_read(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let (mut req, fetch, _fetch_guard) = fetching_read(&st, &ds, &p, &method, &params, &headers)?;
    let page_generation = params.get("pageGeneration").map(str::to_owned);
    if page_generation.is_some() && (fetch.is_some() || kept_requested(&uri)) {
        return Err(bad(
            "pageGeneration requires an asserted listing without fetching imports",
        ));
    }
    if let Some(a) = kept_args(&params, &headers, &["type", "about", "limit", "offset"])? {
        if params.get("format").is_some_and(|f| f != "json") {
            return Err(bad("classification=kept answers JSON: leave out 'format'"));
        }
        let query = onto::wire::kept_axiom_query_of(&a).map_err(ontology_error)?;
        query.validate(&req).map_err(ontology_error)?;
        // the server admits this read to the query memory pool, whose grant the
        // page's rows are charged to
        let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
        let (cancel, _guard) = cancel_on_drop();
        opts.cancel = Some(cancel);
        return blocking(move || {
            let (opts, fetched) = prepare_read(&st, &ds, &mut req, fetch.as_ref(), opts)?;
            let handle = ds.dataset.ontology();
            // one deadline for the scan, the rendering and the serialization, each of
            // which polls the request's controls

            let found = handle
                .kept_axioms(&req, &query, &opts)
                .map_err(ontology_error)?;
            let mut body = onto::wire::kept_axioms_body(&ds.name, &found, &renderer(&ds), &opts)
                .map_err(ontology_error)?;
            if let Some(f) = fetched {
                f.annotate(&mut body);
            }
            let bytes = onto::wire::json_bytes_controlled(&body, &opts).map_err(ontology_error)?;
            drop(body);
            let resp = ([(header::CONTENT_TYPE, "application/json")], bytes).into_response();
            Ok(with_commit(resp, &ds, found.read.commit))
        })
        .await;
    }
    let types = match params.get("type") {
        None => None,
        Some(t) => Some(onto::parse_axiom_types(t).map_err(|e| bad(e.to_string()))?),
    };
    let about = params
        .get("about")
        .map(|a| a.trim_start_matches('<').trim_end_matches('>').to_string());
    let ofn = match params.get("format") {
        None | Some("json") => false,
        Some("ofn") => true,
        Some(f) => return Err(bad(format!("format must be json or ofn, not '{f}'"))),
    };
    let assertions = match params.get("assertions") {
        None => false,
        Some(v) => truthy(v),
    };
    let number = |k: &str, default: usize, max: usize| -> ApiResult<usize> {
        match params.get(k) {
            None => Ok(default),
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| *n <= max)
                .ok_or_else(|| bad(format!("{k} must be an integer from 0 to {max}"))),
        }
    };
    let limit = number("limit", DEFAULT_LIMIT, MAX_LIMIT)?.max(1);
    let offset = number("offset", 0, usize::MAX)?;
    let opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    blocking(move || {
        let (opts, fetched) = prepare_read(&st, &ds, &mut req, fetch.as_ref(), opts)?;
        // one deadline for the read and everything after it

        let o = ds
            .dataset
            .ontology()
            .open(&req, &opts)
            .map_err(ontology_error)?;
        let q = AxiomQuery {
            types,
            about,
            assertions,
            limit,
            offset,
        };
        let seq = o.snapshot.commit;
        let id = ds.store.dataset_id();
        let tag = conditional::etag(id, seq, &tag_format("owl", &req));
        let pinned = fetched.is_none();
        if pinned && !conditional::ontology_matches(&headers, id, seq, &tag) {
            return Err(err_code(
                StatusCode::PRECONDITION_FAILED,
                "precondition-failed",
                "the ontology commit or import targets changed",
            ));
        }
        // Assertion offsets follow GSPO IDs. Compaction can reorder them
        // without changing the summary tag. Scope the generation UID to
        // this process so a restart cannot accidentally reuse a token.
        static PROCESS: std::sync::LazyLock<uuid::Uuid> =
            std::sync::LazyLock::new(uuid::Uuid::new_v4);
        let generation = format!("{}-{}", PROCESS.simple(), o.snapshot.generation.uid);
        if page_generation.as_ref().is_some_and(|g| g != &generation) {
            return Err(err_code(
                StatusCode::PRECONDITION_FAILED,
                "precondition-failed",
                "the ontology storage generation changed, restart pagination",
            ));
        }
        let respond = |mut resp: axum::response::Response| {
            // This is the summary validator, not a cache validator for
            // this particular page or its serialization.
            if pinned {
                resp.headers_mut().insert(
                    "sparkles-ontology-etag",
                    tag.parse().expect("generated entity tag"),
                );
                resp.headers_mut().insert(
                    "sparkles-ontology-generation",
                    generation.parse().expect("generated generation token"),
                );
            }
            with_commit(resp, &ds, seq)
        };
        let (page, unmapped) =
            if !ofn && assertions && offset == 0 && q.types.is_none() && q.about.is_none() {
                let (page, unmapped) =
                    onto::wire::axiom_page_with_unmapped(&o, &q, &opts).map_err(ontology_error)?;
                (page, Some(unmapped))
            } else {
                (axiom_page(&o, &q, &opts).map_err(ontology_error)?, None)
            };
        if let Some(a) = &q.about
            && page.total == 0
            && !mentioned(&o, a)
        {
            return Err(err_code(
                StatusCode::NOT_FOUND,
                "not-found",
                format!("the ontology neither declares nor uses <{a}>"),
            ));
        }
        let r = renderer(&ds);
        if ofn {
            let doc = owl::ofn::document(&r, &o.ontology.header, page.items.iter().map(|(a, _)| a));
            let mut resp = (
                [(header::CONTENT_TYPE, "text/owl-functional; charset=utf-8")],
                doc,
            )
                .into_response();
            if req.inferences
                && let Ok(v) = axum::http::HeaderValue::from_str(&inferences_header_value(
                    o.inferences.as_ref(),
                ))
            {
                resp.headers_mut()
                    .insert(sparkles_runtime::reasoning::SPARKLES_INFERENCES, v);
            }
            return Ok(respond(resp));
        }
        let mut j = page_body(&ds.name, &o, &req, &r, &page);
        if let Some(u) = unmapped {
            j["unmapped"] = json!(u.count);
            j["unmappedTriples"] = json!(
                u.triples
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            );
        }
        if let Some(f) = fetched {
            f.annotate(&mut j);
        }
        Ok(respond(Json(j).into_response()))
    })
    .await
}

fn number_param(
    params: &Params,
    k: &str,
    default: usize,
    min: usize,
    max: usize,
) -> ApiResult<usize> {
    match params.get(k) {
        None => Ok(default),
        Some(v) => v
            .parse::<usize>()
            .ok()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| bad(format!("{k} must be an integer from {min} to {max}"))),
    }
}

/// `GET /api/v1/datasets/{ds}/ontology/entities`: the entities the ontology declares or, in a lenient
/// read, types by use, of the kinds in `kind` (all by default), one page at a time.
pub(super) async fn entities(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let (mut req, fetch, _fetch_guard) = fetching_read(&st, &ds, &p, &method, &params, &headers)?;
    let kinds = match params.get("kind") {
        None => None,
        Some(k) => Some(onto::wire::parse_entity_kinds(k).map_err(|e| bad(e.to_string()))?),
    };
    let limit = number_param(&params, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?;
    let offset = number_param(&params, "offset", 0, 0, usize::MAX)?;
    let opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    blocking(move || {
        let (opts, fetched) = prepare_read(&st, &ds, &mut req, fetch.as_ref(), opts)?;
        let handle = ds.dataset.ontology();

        let o = handle.open(&req, &opts).map_err(ontology_error)?;
        let mut j = onto::wire::entities_body(&ds.name, &o, &req, kinds.as_ref(), limit, offset);
        if let Some(f) = fetched {
            f.annotate(&mut j);
        }
        Ok(with_commit(Json(j).into_response(), &ds, o.snapshot.commit))
    })
    .await
}

/// `GET /api/v1/datasets/{ds}/ontology/entity`: what the ontology says about the entity `iri`: its
/// kinds, labels and annotations, and for each kind its superclasses, domains, ranges,
/// types and the other accessors of spec F21 §2.1. `assertions=true` also streams the
/// instances of a class and the types and property assertions of an individual from the
/// store, at most `limit` of each.
pub(super) async fn entity(
    st: St,
    name: Path<String>,
    p: Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let kept = kept_requested(&uri);
    let answer = entity_read(st, name, p, method, uri, headers).await;
    if kept { no_store(answer) } else { answer }
}

async fn entity_read(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let (mut req, fetch, _fetch_guard) = fetching_read(&st, &ds, &p, &method, &params, &headers)?;
    let kept_args = kept_args(&params, &headers, &[])?;
    let iri = params
        .get("iri")
        .ok_or_else(|| bad("iri names the entity"))?
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_string();
    let kind = match params.get("kind") {
        None => None,
        Some(k) => Some(owl::EntityKind::parse(k).ok_or_else(|| {
            bad(format!(
                "kind must be one of {}, not '{k}'",
                owl::EntityKind::ALL.map(|k| k.name()).join(", ")
            ))
        })?),
    };
    let q = onto::wire::EntityQuery {
        iri,
        kind,
        assertions: params.get("assertions").is_some_and(truthy),
        limit: number_param(&params, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?,
    };
    let kept = match &kept_args {
        Some(a) => {
            let k = onto::wire::kept_entity_query_of(a, &q)
                .map_err(ontology_error)?
                .expect("classification=kept");
            k.validate(&req).map_err(ontology_error)?;
            Some(k)
        }
        None => None,
    };
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    // a kept read stops when its client goes away
    let _guard = kept.is_some().then(|| {
        let (cancel, guard) = cancel_on_drop();
        opts.cancel = Some(cancel);
        guard
    });
    blocking(move || {
        let (opts, fetched) = prepare_read(&st, &ds, &mut req, fetch.as_ref(), opts)?;
        let handle = ds.dataset.ontology();

        let o = handle.open(&req, &opts).map_err(ontology_error)?;
        let mut j = onto::wire::entity_body(&ds.name, &o, &req, &renderer(&ds), &q, &opts)
            .map_err(ontology_error)?;
        if let Some(k) = &kept {
            let found = handle
                .kept_entity_at_opened(&req, &o, k, &opts)
                .map_err(ontology_error)?;
            j["classification"] = onto::wire::kept_entity_json(&found).map_err(ontology_error)?;
        }
        if let Some(f) = fetched {
            f.annotate(&mut j);
        }
        Ok(with_commit(Json(j).into_response(), &ds, o.snapshot.commit))
    })
    .await
}

/// Whether a request names the kept classification with `classification`, whatever
/// its value, so that every answer to it, a refusal included, is never cached.
fn kept_requested(uri: &Uri) -> bool {
    Params::from_query(uri).get("classification").is_some()
}

/// The selectors of a read of the kept classification through `GET .../axioms` or
/// `GET .../entity` (`classification=kept`, roadmap item 588), as the library's wire
/// arguments, with `keys` of the route's own members, or `None` when the read does not
/// select it. `elOnly` and `resultId` need `classification=kept`, and `inferences` does
/// not go with it.
fn kept_args(
    params: &Params,
    headers: &HeaderMap,
    keys: &[&str],
) -> ApiResult<Option<serde_json::Map<String, serde_json::Value>>> {
    for key in ["classification", "elOnly", "resultId"] {
        if params.all(key).len() > 1 {
            return Err(bad(format!("duplicate selector '{key}'")));
        }
    }
    if let Some(value) = params.get("elOnly")
        && !matches!(value, "true" | "false")
    {
        return Err(bad("elOnly: true or false"));
    }
    let mut a = browse_args(
        params,
        headers,
        &[&["classification", "resultId"], keys].concat(),
        &["elOnly", "assertions"],
    );
    if let Some(v) = params.get("inferences") {
        a.insert("inferences".into(), json!(truthy(v)));
    }
    if !onto::wire::kept_selected(&a).map_err(ontology_error)? {
        return Ok(None);
    }
    // a kept read takes each selector once, `graph` apart, and booleans as written
    for (key, _) in &params.0 {
        if key != "graph" && params.all(key).len() > 1 {
            return Err(bad(format!("duplicate selector '{key}'")));
        }
    }
    for key in ["inferences", "assertions"] {
        if let Some(value) = params.get(key)
            && !matches!(value, "true" | "false")
        {
            return Err(bad(format!("{key}: true or false")));
        }
    }
    numbers(&mut a, &["offset", "limit"])?;
    Ok(Some(a))
}

/// A read of kept state is never cached: availability changes without a data commit.
fn no_store(answer: ApiResult) -> ApiResult {
    let mut response = answer.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// `POST /api/v1/datasets/{ds}/ontology/check`: one report per profile in `profiles` (`dl` when
/// none), over the terminology and, unless `assertions` is false, the assertions.
pub(super) async fn check(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let o = body_object(
        &bytes,
        &[
            "graph",
            "imports",
            "mode",
            "inferences",
            "profiles",
            "assertions",
            "maxViolations",
        ],
    )?;
    let mut req = request_body(&o, request_of(&st, &ds, &params)?)?;
    let fetch = read_fetch(&st, &ds, &p, &req, &params, &headers)?;
    let mut check = CheckRequest::default();
    if let Some(v) = params.get("profiles") {
        check.profiles = onto::parse_profiles(v).map_err(|e| bad(e.to_string()))?;
    }
    match o.get("profiles") {
        None | Some(J::Null) => {}
        Some(J::Array(a)) => {
            let mut ps: Vec<Profile> = Vec::new();
            for v in a {
                let s = v
                    .as_str()
                    .ok_or_else(|| bad("profiles: a list of el, ql, rl and dl"))?;
                ps.extend(onto::parse_profiles(s).map_err(|e| bad(e.to_string()))?);
            }
            check.profiles = ps;
        }
        Some(J::String(s)) => {
            check.profiles = onto::parse_profiles(s).map_err(|e| bad(e.to_string()))?
        }
        Some(_) => return Err(bad("profiles: a list of el, ql, rl and dl")),
    }
    if check.profiles.is_empty() {
        check.profiles = vec![Profile::Dl];
    }
    match o.get("assertions") {
        None | Some(J::Null) => {}
        Some(J::Bool(b)) => check.assertions = *b,
        Some(_) => return Err(bad("assertions: true or false")),
    }
    match o.get("maxViolations") {
        None | Some(J::Null) => {}
        Some(v) => {
            check.max_violations = v
                .as_u64()
                .filter(|n| (1..=MAX_LIMIT as u64).contains(n))
                .ok_or_else(|| bad(format!("maxViolations: an integer from 1 to {MAX_LIMIT}")))?
                as usize;
        }
    }
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    let (fetch, _cancel_on_drop) = fetch.unzip();
    // a check that fetches stops with its fetches when the client goes away
    if let Some(f) = &fetch {
        opts.cancel.get_or_insert_with(|| f.cancel.clone());
    }
    blocking(move || {
        // one deadline for the read and everything after it
        let opts = ds
            .dataset
            .ontology()
            .anchored(&opts)
            .map_err(ontology_error)?;
        let fetched = match &fetch {
            Some(f) => Some(imports::fetch_for_read(&st, &ds, &mut req, f, &opts)?),
            None => None,
        };
        let o = ds
            .dataset
            .ontology()
            .open(&req, &opts)
            .map_err(ontology_error)?;
        let reports = onto::check_opened(&o, &check, &opts).map_err(ontology_error)?;
        let mut j = check_body(
            &ds.name,
            &o,
            &req,
            &renderer(&ds),
            &reports,
            check.assertions,
        );
        if let Some(f) = &fetched {
            f.annotate(&mut j);
        }
        Ok(with_commit(Json(j).into_response(), &ds, o.snapshot.commit))
    })
    .await
}

/// `POST /api/v1/datasets/{ds}/ontology/parse`: read Manchester `text` against the ontology (spec
/// U12), as `as` says: a class expression (the default), a data range, an individual,
/// a literal or an axiom. The answer has the value in its JSON form, in functional-style
/// syntax and as the Manchester renderer writes it back. Text that does not parse is a
/// `400` with the code `invalid-manchester`, its `reason` (`syntax`, `unknown`,
/// `ambiguous` or `kind`), its span as `start` and `end` in UTF-16 code units, and the
/// `candidates` of an ambiguous name.
pub(super) async fn parse(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    bytes: Bytes,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let o = body_object(&bytes, &["graph", "imports", "mode", "text", "as"])?;
    let req = dataset_only(request_body(&o, request_of(&st, &ds, &params)?)?)?;
    if req.inferences {
        return Err(bad(
            "a parse reads the asserted axioms: leave out 'inferences'",
        ));
    }
    let text = match o.get("text") {
        Some(J::String(s)) => s.clone(),
        _ => return Err(bad("text: the Manchester text to read")),
    };
    if o.get("as").and_then(J::as_str) == Some("document") {
        let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
        let (cancel, _guard) = cancel_on_drop();
        opts.cancel = Some(cancel);
        let opts = ds
            .dataset
            .ontology()
            .anchored(&opts)
            .map_err(ontology_error)?;
        return blocking(move || {
            Ok(
                Json(onto::wire::document_body(&text, &opts).map_err(ontology_error)?)
                    .into_response(),
            )
        })
        .await;
    }
    let what = match o.get("as") {
        None | Some(J::Null) => onto::wire::what_of(None),
        Some(J::String(s)) => onto::wire::what_of(Some(s)),
        Some(_) => return Err(bad("as: a string")),
    }
    .map_err(ontology_error)?;
    let opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    blocking(move || {
        let handle = ds.dataset.ontology();
        let opts = handle.anchored(&opts).map_err(ontology_error)?;
        let o = handle.open(&req, &opts).map_err(ontology_error)?;
        let parsed = handle
            .parse_manchester(&o, &text, what, &opts)
            .map_err(ontology_error)?;
        let body = onto::wire::parse_body(
            &ds.name,
            &o,
            &req,
            &renderer(&ds),
            &handle.vocabulary(&o),
            what,
            &parsed,
        );
        Ok(with_commit(
            Json(body).into_response(),
            &ds,
            o.snapshot.commit,
        ))
    })
    .await
}

/// `POST /api/v1/datasets/{ds}/ontology/dl-query`: a DL query (spec U12). `expression` is a class
/// expression in Manchester syntax, in functional-style syntax with
/// `syntax: "functional"`, or in its JSON form. `reasoning` is `auto` (the default),
/// `el` or `rl`, `answers` lists the answers wanted (every one by default), and `limit`
/// caps each list. The answer lists the classes and individuals by IRI, with the
/// reasoning used, its gaps and notes, and the counts.
pub(super) async fn dl_query(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    bytes: Bytes,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let o = body_object(
        &bytes,
        &[
            "graph",
            "imports",
            "mode",
            "expression",
            "syntax",
            "reasoning",
            "elOnly",
            "answers",
            "limit",
            "threads",
            "maxDerived",
        ],
    )?;
    let req = dataset_only(request_body(&o, request_of(&st, &ds, &params)?)?)?;
    let (q, limit) = onto::wire::dl_query_of(&o).map_err(ontology_error)?;
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    // a client that goes away stops the run
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    opts.cancel = Some(cancel);
    blocking(move || {
        let handle = ds.dataset.ontology();
        let opts = handle.anchored(&opts).map_err(ontology_error)?;
        let opened = handle.open(&req, &opts).map_err(ontology_error)?;
        let prefixes: Vec<(String, String)> = ds.dataset.prefixes().into_iter().collect();
        let q = onto::wire::dl_expression(&handle, &opened, &o, q, &prefixes, &opts)
            .map_err(ontology_error)?;
        let out = handle
            .dl_query_opened_admitted(opened, &req, &q, &opts)
            .map_err(ontology_error)?;
        let seq = out.opened.snapshot.commit;
        let body = onto::wire::dl_query_body(
            &ds.name,
            &out,
            &req,
            &renderer(&ds),
            &handle.vocabulary(&out.opened),
            limit,
        );
        Ok(with_commit(Json(body).into_response(), &ds, seq))
    })
    .await
}

/// `POST /api/v1/datasets/{ds}/ontology/module`: the locality module of the entities `seed` names
/// (spec F24). `kind` is `star` (the default), `bot` or `top`, `assertions` false reads
/// the terminology alone, `annotations` adds the annotation assertions about the module's
/// entities, and a module of more than `maxAxioms` axioms is refused rather than cut.
pub(super) async fn module(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    bytes: Bytes,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let o = body_object(
        &bytes,
        &[
            "graph",
            "imports",
            "mode",
            "seed",
            "kind",
            "assertions",
            "annotations",
            "maxAxioms",
        ],
    )?;
    let req = dataset_only(request_body(&o, request_of(&st, &ds, &params)?)?)?;
    let m = onto::wire::module_request_of(&o).map_err(ontology_error)?;
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    // a client that goes away stops the extraction
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    opts.cancel = Some(cancel);
    blocking(move || {
        let handle = ds.dataset.ontology();
        // one deadline for the extraction, the rendering and the serialization
        let opts = handle.anchored(&opts).map_err(ontology_error)?;
        let out = handle.module(&req, &m, &opts).map_err(ontology_error)?;
        let seq = out.opened.snapshot.commit;
        let bytes = onto::wire::module_body(&ds.name, &out, &req, &renderer(&ds), &opts)
            .and_then(|body| body.into_bytes(&opts))
            .map_err(ontology_error)?;
        let resp = ([(header::CONTENT_TYPE, "application/json")], bytes).into_response();
        Ok(with_commit(resp, &ds, seq))
    })
    .await
}

/// `POST /api/v1/datasets/{ds}/ontology/guards`: the terminology as closed-world SHACL shapes in Turtle
/// (spec F21). `severity` is `violation` (the default), `warning` or `info`, and an
/// ontology that compiles to more than `maxShapes` shapes is refused. Nothing is
/// installed. `PUT /api/v1/datasets/{ds}/settings/validation` takes the shapes as a write guard.
pub(super) async fn guards(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    bytes: Bytes,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let o = body_object(
        &bytes,
        &["graph", "imports", "mode", "severity", "maxShapes"],
    )?;
    let req = dataset_only(request_body(&o, request_of(&st, &ds, &params)?)?)?;
    let g = onto::wire::guard_request_of(&o).map_err(ontology_error)?;
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    // a client that goes away stops the compilation
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    opts.cancel = Some(cancel);
    blocking(move || {
        let handle = ds.dataset.ontology();
        // one deadline for the compilation and the serialization
        let opts = handle.anchored(&opts).map_err(ontology_error)?;
        let out = handle
            .shacl_guards(&req, &g, &opts)
            .map_err(ontology_error)?;
        let seq = out.opened.snapshot.commit;
        let bytes = onto::wire::guards_body(&ds.name, &out, &req, &opts)
            .and_then(|body| body.into_bytes(&opts))
            .map_err(ontology_error)?;
        let resp = ([(header::CONTENT_TYPE, "application/json")], bytes).into_response();
        Ok(with_commit(resp, &ds, seq))
    })
    .await
}

/// The axioms of a body member, each in its JSON form or as a string in functional-style
/// syntax with the dataset's prefixes, as the library's edit takes them.
fn axiom_list(
    o: &serde_json::Map<String, J>,
    k: &str,
    prefixes: &[(String, String)],
) -> ApiResult<Vec<Axiom>> {
    match o.get(k) {
        None | Some(J::Null) => Ok(Vec::new()),
        Some(J::Array(a)) => a
            .iter()
            .enumerate()
            .map(|(i, v)| {
                onto::wire::axiom_of(v, &format!("{k}[{i}]"), prefixes).map_err(|e| {
                    let m = match e {
                        Error::Invalid(m) => m,
                        e => e.to_string(),
                    };
                    err_code(StatusCode::BAD_REQUEST, "invalid-axiom", m)
                })
            })
            .collect(),
        Some(_) => Err(bad(format!("{k}: a list of axioms"))),
    }
}

/// The graphs an edit changes: those it names (the default graph when it names none),
/// each once, and the target of its additions.
fn coedit_scope(named: &[GraphRef], target: Option<&GraphRef>) -> Vec<GraphRef> {
    let mut out: Vec<GraphRef> = Vec::new();
    for g in named {
        if !out.contains(g) {
            out.push(g.clone());
        }
    }
    if out.is_empty() {
        out.push(GraphRef::Default);
    }
    if let Some(t) = target
        && !out.contains(t)
    {
        out.push(t.clone());
    }
    out
}

/// `POST /api/v1/datasets/{ds}/ontology/axioms`: add and remove axioms in one commit. Takes the
/// write parameters of the other write routes (`dryRun`, `receipt`, the commit
/// message header) and `If-Match` with the summary's tag.
pub(super) async fn edit(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    history::reject_at(&params)?;
    let o = body_object(
        &bytes,
        &[
            "graph", "imports", "mode", "add", "remove", "declare", "target", "message", "ifHead",
            "merge", "entity", "refactor",
        ],
    )?;
    let req = dataset_only(request_body(&o, request_of(&st, &ds, &params)?)?)?;
    let merge = match o.get("merge") {
        None | Some(J::Null) => false,
        Some(J::Bool(b)) => *b,
        Some(_) => return Err(bad("merge: true or false")),
    };
    let if_head = match o.get("ifHead") {
        None | Some(J::Null) => None,
        Some(J::Number(n)) => Some(
            n.as_u64()
                .ok_or_else(|| bad("ifHead: non-negative integer commit number"))?,
        ),
        Some(_) => return Err(bad("ifHead: non-negative integer commit number")),
    };
    let entity_hint = match o.get("entity") {
        None | Some(J::Null) => None,
        Some(J::String(s)) => {
            let iri = s.trim().trim_start_matches('<').trim_end_matches('>');
            oxrdf::NamedNode::new(iri)
                .map_err(|e| bad(format!("entity: invalid IRI {s:?}: {e}")))?;
            Some(iri.to_string())
        }
        Some(_) => return Err(bad("entity: an IRI string")),
    };
    let merge_base = if merge {
        let base =
            if_head.or_else(|| conditional::if_match_commit(&headers, ds.store.dataset_id()));
        Some(base.ok_or_else(|| bad("merge requires ifHead or a single commit If-Match header"))?)
    } else {
        None
    };
    let prefixes: Vec<(String, String)> = ds.dataset.prefixes().into_iter().collect();
    let edit = EditRequest {
        add: axiom_list(&o, "add", &prefixes)?,
        remove: axiom_list(&o, "remove", &prefixes)?,
        declare: match o.get("declare") {
            None | Some(J::Null) => None,
            Some(J::Bool(b)) => Some(*b),
            Some(_) => return Err(bad("declare: true or false")),
        },
        graph: match o.get("target") {
            None | Some(J::Null) => None,
            Some(J::String(g)) => Some(graph_ref(g)?),
            Some(_) => return Err(bad("target: the graph that takes the added axioms")),
        },
        message: match o.get("message") {
            None | Some(J::Null) => None,
            Some(J::String(m)) => {
                sparkles::annotations::validate_user_message(m)?.map(|message| message.to_string())
            }
            Some(_) => return Err(bad("message: a string")),
        },
    };
    let refactor = o
        .get("refactor")
        .map(|v| {
            serde_json::from_value::<onto::refactor::Refactor>(v.clone())
                .map_err(|e| bad(e.to_string()))
        })
        .transpose()?;
    if refactor.is_some()
        && o.keys().any(|k| {
            !matches!(
                k.as_str(),
                "refactor" | "graph" | "message" | "imports" | "mode"
            )
        })
    {
        return Err(bad("refactor takes only graph selectors and a message"));
    }
    if refactor.is_none() && edit.add.is_empty() && edit.remove.is_empty() {
        return Err(bad("name axioms to add or remove"));
    }
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Update);
    let restricted = opts.graphs.is_some();
    let wanted = receipt_wanted(&params, &headers);
    let (mut wopts, _cancel_on_drop) = body_write_options(&st, &params, &headers, Some(&p))?;
    wopts.opts.graphs = opts.graphs.clone();
    if merge_base.is_none() && wopts.opts.precondition.is_none() {
        wopts.opts.precondition =
            conditional::write_precondition(&headers, ds.store.dataset_id(), &Target::Dataset);
    }
    // A summary If-Match pins more than the RDF commit. Check the exact
    // context used to open the ontology, under the writer, and recheck it
    // at publication in case the vocabulary catalog changed during the edit.
    let conditional_edit = merge_base.is_none() && headers.contains_key(header::IF_MATCH);
    if conditional_edit {
        let prior = wopts.opts.precondition.take();
        let conditions = headers.clone();
        let id = ds.store.dataset_id();
        let format = tag_format("owl", &req);
        wopts.opts.precondition = Some(sparkles::guard::Precondition::new(move |head| {
            if let Some(check) = &prior {
                check.check(head)?;
            }
            let tag = conditional::etag(id, head.commit, &format);
            if !conditional::ontology_matches(&conditions, id, head.commit, &tag) {
                return Err(Error::PreconditionFailed(
                    "the ontology import targets changed".into(),
                ));
            }
            Ok(())
        }));
    }
    let map_lock =
        (conditional_edit && req.imports != ImportMode::None).then(|| imports::lock(&ds));
    if map_lock.is_some() {
        use sparkles::guard::PublishHook;
        let (app, dataset, targets) = (st.clone(), ds.clone(), req.import_targets.clone());
        let check = PublishHook::new(move || {
            if imports::targets(&app, &dataset) != targets {
                return Err(Error::PreconditionFailed(
                    "the ontology import targets changed".into(),
                ));
            }
            Ok(())
        });
        wopts.opts.before_publish = Some(match wopts.opts.before_publish.take() {
            Some(prior) => PublishHook::compose(prior, check),
            None => check,
        });
    }
    let dry = wopts
        .opts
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
                &wopts.opts,
            )
        })
        .transpose()?;
    let (wopts, timeout) = wopts.start();
    let dry = dry.map(|request| request.started(&wopts));
    opts.cancel = wopts.cancel.clone();
    opts.deadline = wopts.deadline;
    opts.timeout = None;
    opts.write = wopts;
    if let Some(op) = refactor {
        if !p.can_at(
            &ds.name,
            Endpoint::Query,
            sparkles_runtime::auth::Level::Read,
        ) || p
            .view(&ds.name, Endpoint::Query)
            .is_some_and(|v| !v.reads_everything())
        {
            return Err(err(
                StatusCode::FORBIDDEN,
                "refactoring needs a complete read view",
            ));
        }
        if dry.is_none() && conditional::if_match_commit(&headers, ds.store.dataset_id()).is_none()
        {
            return Err(bad(
                "preview the refactor and send If-Match for its source revision",
            ));
        }
        if let Some(message) = edit.message {
            opts.write.message = Some(Arc::from(message));
        }
        return blocking(
            move || match (ds.dataset.ontology().refactor(&req, &op, &opts), dry) {
                (Err(Error::DryRun(preview)), Some(d)) => Ok(d.respond(&ds, &preview)),
                (Err(e @ Error::Invalid(_)), _) => Err(ontology_error(e)),
                (Err(e), _) => Err(write_error(e, restricted)),
                (Ok(receipt), _) => Ok(write_response(
                    &ds,
                    StatusCode::OK,
                    Some(json!({"commit":receipt.commit.seq})),
                    &receipt,
                    wanted,
                    restricted,
                )),
            },
        )
        .await;
    }
    // the graphs the write changes: the named graphs and the target of its additions
    let scope = coedit_scope(&req.graphs, edit.graph.as_ref());
    // the merge reply shows remote changes only as the caller's diff view does
    let can_diff = p.kind == sparkles_runtime::auth::Kind::Local
        || p.can_at(
            &ds.name,
            Endpoint::Diff,
            sparkles_runtime::auth::Level::Read,
        );
    let show_opts = (merge_base.is_some() && can_diff).then(|| {
        let mut o = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Diff);
        o.cancel = opts.cancel.clone();
        o.deadline = opts.deadline;
        o.timeout = None;
        o
    });
    let max_axioms = st.coedit.limits().max_delta_axioms;
    let st_for_broadcast = Arc::clone(&st);
    let p_for_broadcast = p.clone();
    blocking(move || {
        let (e, merge_outcome) = if let Some(base_commit) = merge_base {
            let mut diff_opts = opts.clone();
            diff_opts.write = Default::default();
            const MAX_MERGE_ATTEMPTS: usize = 5;
            let mut attempt = 0usize;
            loop {
                attempt += 1;
                let (checked_head, mo) = coedit::plan_concurrent_merge(
                    &ds,
                    &req,
                    &scope,
                    &edit,
                    base_commit,
                    entity_hint.as_deref(),
                    &diff_opts,
                    show_opts.as_ref(),
                    max_axioms,
                )
                .map_err(|e| e.into_api_error(&ds))?;
                let r = ds.dataset.ontology().edit_from_head(
                    &req,
                    edit.graph.as_ref(),
                    edit.message.as_deref(),
                    &opts,
                    |_head, _r| {},
                    |opened| {
                        if opened.snapshot.commit != checked_head {
                            return Err(opened.snapshot.commit);
                        }
                        Ok((edit.clone(), ()))
                    },
                );
                match (r, &dry) {
                    (
                        Err(sparkles::handles::ontology::EditFromHeadError::Store(Error::DryRun(
                            preview,
                        ))),
                        Some(d),
                    ) => return Ok(d.respond(&ds, &preview)),
                    (
                        Err(sparkles::handles::ontology::EditFromHeadError::Build(actual_head)),
                        _,
                    ) => {
                        if attempt < MAX_MERGE_ATTEMPTS {
                            coedit::await_published(&ds, actual_head, &diff_opts);
                            continue;
                        }
                        return Err(coedit::MergePlanError::HeadRaced {
                            base: base_commit,
                            head: actual_head,
                        }
                        .into_api_error(&ds));
                    }
                    (
                        Err(sparkles::handles::ontology::EditFromHeadError::Store(
                            e @ Error::Invalid(_),
                        )),
                        _,
                    ) => {
                        return Err(ontology_error(e));
                    }
                    (Err(sparkles::handles::ontology::EditFromHeadError::Store(e)), _) => {
                        return Err(write_error(e, restricted));
                    }
                    (Ok((e, ())), _) => break (e, Some(mo)),
                }
            }
        } else {
            // Match the map-before-writer ordering of catalog loads and
            // fetches. Never wait on the map while holding the dataset writer.
            let _guard = if let Some(lock) = &map_lock {
                let held = loop {
                    opts.write.check().map_err(|e| write_error(e, restricted))?;
                    if let Some(held) = lock.try_lock_for(std::time::Duration::from_millis(50)) {
                        break held;
                    }
                };
                if imports::targets(&st, &ds) != req.import_targets {
                    return Err(err_code(
                        StatusCode::PRECONDITION_FAILED,
                        "precondition-failed",
                        "the ontology import targets changed",
                    ));
                }
                Some(held)
            } else {
                None
            };
            let r = ds.dataset.ontology().edit(&req, &edit, &opts);
            let e = match (r, dry) {
                (Err(Error::DryRun(preview)), Some(d)) => return Ok(d.respond(&ds, &preview)),
                (Err(e @ Error::Invalid(_)), _) => return Err(ontology_error(e)),
                (r, _) => r.map_err(|e| write_error(e, restricted))?,
            };
            (e, None)
        };
        coedit::broadcast_commit(
            &st_for_broadcast.coedit,
            &ds,
            &scope,
            &p_for_broadcast,
            &e,
            entity_hint.as_deref(),
        );
        let r = renderer(&ds);
        let mut body = edit_body(&e, &r);
        if let Some(mo) = merge_outcome
            && let Some(map) = body.as_object_mut()
        {
            let list = |axioms: &[Axiom]| {
                json!(
                    axioms
                        .iter()
                        .map(|a| json!({
                            "axiom": onto::wire::axiom_json(a, None, &r),
                            "ofn": r.axiom(a),
                        }))
                        .collect::<Vec<_>>()
                )
            };
            map.insert("merged".into(), json!(mo.merged));
            map.insert("baseCommit".into(), json!(mo.base_commit));
            if mo.merged {
                map.insert("remoteAdded".into(), list(&mo.remote_added));
                map.insert("remoteRemoved".into(), list(&mo.remote_removed));
                map.insert("remoteTruncated".into(), json!(mo.remote_truncated));
            }
        }
        Ok(write_response(
            &ds,
            StatusCode::OK,
            Some(body),
            &e.receipt,
            wanted,
            restricted,
        ))
    })
    .await
    .map_err(|e| with_timeout(e, timeout))
}

/// `DELETE /api/v1/datasets/{ds}/ontology/entity?iri=IRI`: remove an entity in one commit, with its
/// declarations, the axioms that mention it and the assertions about it in the graphs
/// read (spec F21 §5.3). Takes the write parameters of the other write routes (`dryRun`,
/// `receipt`, the commit message header or `message`) and `If-Match` with the summary's
/// tag. Answers as an edit does, so `removedAxioms` lists what the removal took.
pub(super) async fn remove_entity(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    history::reject_at(&params)?;
    let req = dataset_only(request_of(&st, &ds, &params)?)?;
    if req.inferences {
        return Err(bad(
            "a removal changes the asserted axioms: leave out 'inferences'",
        ));
    }
    let iri = params
        .get("iri")
        .ok_or_else(|| bad("iri names the entity to remove"))?
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_string();
    if iri.is_empty() {
        return Err(bad("iri names the entity to remove"));
    }
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Update);
    let restricted = opts.graphs.is_some();
    let wanted = receipt_wanted(&params, &headers);
    let (mut wopts, _cancel_on_drop) = body_write_options(&st, &params, &headers, Some(&p))?;
    wopts.opts.graphs = opts.graphs.clone();
    if let Some(m) = params.get("message") {
        wopts.opts.message = sparkles::annotations::validate_user_message(m)?;
    }
    if wopts.opts.precondition.is_none() {
        wopts.opts.precondition =
            conditional::write_precondition(&headers, ds.store.dataset_id(), &Target::Dataset);
    }
    let dry = wopts
        .opts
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
                &wopts.opts,
            )
        })
        .transpose()?;
    let (wopts, timeout) = wopts.start();
    let dry = dry.map(|request| request.started(&wopts));
    opts.cancel = wopts.cancel.clone();
    opts.deadline = wopts.deadline;
    opts.timeout = None;
    opts.write = wopts;
    let scope = coedit_scope(&req.graphs, None);
    let st_for_broadcast = Arc::clone(&st);
    let p_for_broadcast = p.clone();
    blocking(move || {
        let r = ds.dataset.ontology().remove_entity(&req, &iri, &opts);
        let e = match (r, dry) {
            (Err(Error::DryRun(preview)), Some(d)) => return Ok(d.respond(&ds, &preview)),
            (Err(e @ Error::Invalid(_)), _) => return Err(ontology_error(e)),
            (r, _) => r.map_err(|e| write_error(e, restricted))?,
        };
        coedit::broadcast_commit(
            &st_for_broadcast.coedit,
            &ds,
            &scope,
            &p_for_broadcast,
            &e,
            Some(&iri),
        );
        let body = edit_body(&e, &renderer(&ds));
        Ok(write_response(
            &ds,
            StatusCode::OK,
            Some(body),
            &e.receipt,
            wanted,
            restricted,
        ))
    })
    .await
    .map_err(|e| with_timeout(e, timeout))
}

/// `GET /api/v1/datasets/{ds}/ontology/diff?from=&to=`: the axioms that differ between two commits
/// (`to` is the head by default), read as the summary reads the ontology, with the
/// assertions that the changed triples carry when `assertions=true`. `format=text`
/// answers `+ axiom` and `- axiom` lines. `limit` caps each side (1,000 by default).
/// `entity=` keeps the axioms that mention one IRI, as the entity frame's usage reads them.
pub(super) async fn diff(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    if params.get("at").is_some() {
        return Err(bad("a diff takes from and to, not at"));
    }
    let req = dataset_only(request_of(&st, &ds, &params)?)?;
    let from = super::diff::selector(&params, "from")?
        .ok_or_else(|| bad("from names the earlier commit"))?;
    let to = super::diff::selector(&params, "to")?.unwrap_or(sparkles::history::At::Head);
    let assertions = params.get("assertions").is_some_and(truthy);
    let entity = match params.get("entity") {
        None => None,
        Some(v) => {
            let iri = v.trim().trim_start_matches('<').trim_end_matches('>');
            oxrdf::NamedNode::new(iri)
                .map_err(|e| bad(format!("entity: invalid IRI {v:?}: {e}")))?;
            Some(iri.to_string())
        }
    };
    let text = match params.get("format") {
        None | Some("json") => false,
        Some("text") => true,
        Some(f) => return Err(bad(format!("format must be json or text, not '{f}'"))),
    };
    let limit = match params.get("limit") {
        None => 1000,
        Some(v) => v
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=MAX_LIMIT).contains(n))
            .ok_or_else(|| bad(format!("limit must be an integer from 1 to {MAX_LIMIT}")))?,
    };
    let here = ds.branch_name().to_string();
    let main = ds.main().unwrap_or_else(|| ds.clone());
    let side = |key| -> ApiResult<_> {
        let branch = params.get(key).unwrap_or(&here);
        let qualified = sparkles_runtime::auth::on_branch(&name, branch);
        if branch.contains('@') || p.level_at(&qualified, Endpoint::Diff).is_none() {
            return Err(err_code(
                StatusCode::NOT_FOUND,
                "no-such-branch",
                "no such branch",
            ));
        }
        let selected = if branch == here {
            ds.clone()
        } else {
            st.branch_dataset(&main, branch)?
        };
        let opts = CallerContext::for_caller(&st, &selected, &p).options_on(
            &params,
            &qualified,
            Endpoint::Diff,
        );
        Ok((selected, opts, branch.to_owned()))
    };
    let (source, source_opts, from_branch) = side("fromBranch")?;
    let (ds, opts, to_branch) = side("toBranch")?;
    let semantic = params.get("semantic").is_some_and(truthy);
    if semantic && (text || entity.is_some()) {
        return Err(bad("semantic diff requires JSON without an entity filter"));
    }
    blocking(move || {
        let handle = ds.dataset.ontology();
        let before = source.dataset.ontology();
        let opts = handle.anchored(&opts)?;
        let mut source_opts = before.anchored(&source_opts)?;
        source_opts.deadline = opts.deadline;
        let mut d = if from_branch == to_branch {
            handle.diff(&req, &from, &to, assertions, &opts)
        } else {
            handle.diff_from(&req, (&before, &from, &source_opts), &to, assertions, &opts)
        }
        .map_err(ontology_error)?;
        if let Some(iri) = &entity {
            d.added.retain(|c| c.axiom.mentions(iri));
            d.removed.retain(|c| c.axiom.mentions(iri));
        }
        let r = renderer(&ds);
        let resp = if text {
            (
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                diff_lines(&d, limit, &r),
            )
                .into_response()
        } else {
            let mut j = diff_body(&ds.name, &d, &req, assertions, limit, &r);
            j["fromBranch"] = json!(from_branch);
            j["toBranch"] = json!(to_branch);
            if semantic {
                handle.semantic_diff_from(
                    (&before, &source_opts),
                    &req,
                    &mut j,
                    &d,
                    limit,
                    &opts,
                )?;
            }
            if let Some(iri) = &entity {
                j["entity"] = json!(iri);
            }
            Json(j).into_response()
        };
        for (branch, selected) in [(&from_branch, &source), (&to_branch, &ds)] {
            if selected
                .store
                .branch_identity()
                .is_none_or(|(name, _)| name != *branch)
            {
                return Err(err(
                    StatusCode::CONFLICT,
                    "branch changed during comparison",
                ));
            }
        }
        Ok(with_commit(resp, &ds, d.to))
    })
    .await
}

/// The language tags of an `Accept-Language` header, most preferred first: tags with a
/// weight of zero, `*` and malformed tags are left out.
fn accept_languages(headers: &HeaderMap) -> Vec<String> {
    let Some(v) = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
    else {
        return Vec::new();
    };
    let mut tags: Vec<(u32, usize, String)> = Vec::new();
    for (i, part) in v.split(',').enumerate() {
        let mut it = part.split(';');
        let tag = it.next().unwrap_or("").trim();
        let mut q = 1000u32;
        for p in it {
            if let Some(w) = p.trim().strip_prefix("q=") {
                q = w
                    .trim()
                    .parse::<f32>()
                    .map_or(0, |w| (w.clamp(0.0, 1.0) * 1000.0) as u32);
            }
        }
        if q == 0 || tag.is_empty() || tag == "*" {
            continue;
        }
        if oxilangtag::LanguageTag::parse(tag).is_err() {
            continue;
        }
        tags.push((q, i, tag.to_string()));
    }
    tags.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    tags.into_iter().map(|(_, _, t)| t).collect()
}

/// `GET /api/v1/datasets/{ds}/ontology/search`: the entities whose labels, synonyms, short forms or
/// definitions match `q`, ranked for typeahead with typo tolerance, from the branch's
/// entity index (`kind`, `lang` or `Accept-Language`, `limit`, `offset`, `fuzzy`,
/// `definitions`, and the graphs of the ontology read).
pub(super) async fn search(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let (mut req, fetch, _fetch_guard) = fetching_read(&st, &ds, &p, &method, &params, &headers)?;
    let mut a = serde_json::Map::new();
    let q = params
        .get("q")
        .ok_or_else(|| bad("q is the text searched for"))?;
    a.insert("q".into(), json!(q));
    let kinds = params.all("kind");
    if !kinds.is_empty() {
        a.insert("kind".into(), json!(kinds.join(",")));
    }
    match params.get("lang") {
        Some(l) => {
            a.insert("lang".into(), json!(l));
        }
        None => {
            a.insert("lang".into(), json!(accept_languages(&headers)));
        }
    }
    for k in ["limit", "offset"] {
        if let Some(v) = params.get(k) {
            a.insert(k.into(), json!(v));
        }
    }
    for k in ["fuzzy", "definitions"] {
        if let Some(v) = params.get(k) {
            a.insert(k.into(), json!(truthy(v)));
        }
    }
    let s = onto::wire::search_request_of(&a).map_err(|e| bad(e.to_string()))?;
    if fetch.is_some() && req.inferences {
        return Err(bad("this read cannot fetch imports with inferences"));
    }
    let opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    blocking(move || {
        let (opts, fetched) = prepare_read(&st, &ds, &mut req, fetch.as_ref(), opts)?;
        let found = ds
            .dataset
            .ontology()
            .search(&req, &s, &opts)
            .map_err(ontology_error)?;
        let mut j = onto::wire::search_body(&ds.name, &s, &found);
        if let Some(f) = fetched {
            f.annotate(&mut j);
        }
        Ok(with_commit(Json(j).into_response(), &ds, found.commit))
    })
    .await
}

/// The members of a browser request that the query parameters give, with the caller's
/// languages from `lang` or `Accept-Language`.
fn browse_args(
    params: &Params,
    headers: &HeaderMap,
    keys: &[&str],
    flags: &[&str],
) -> serde_json::Map<String, serde_json::Value> {
    let mut a = serde_json::Map::new();
    for k in keys {
        if let Some(v) = params.get(k) {
            a.insert((*k).into(), json!(v));
        }
    }
    for k in flags {
        if let Some(v) = params.get(k) {
            a.insert((*k).into(), json!(truthy(v)));
        }
    }
    match params.get("lang") {
        Some(l) => a.insert("lang".into(), json!(l)),
        None => a.insert("lang".into(), json!(accept_languages(headers))),
    };
    a
}

/// Parse the numbers of a browser request, which the library reads as JSON numbers.
fn numbers(a: &mut serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> ApiResult<()> {
    for k in keys {
        if let Some(serde_json::Value::String(v)) = a.get(*k) {
            let n: u64 = v
                .parse()
                .map_err(|_| bad(format!("{k} must be a non-negative integer, not '{v}'")))?;
            a.insert((*k).into(), json!(n));
        }
    }
    Ok(())
}

/// A JSON answer with the commit it read as its entity tag, or `304` when the caller
/// already has it.
fn tagged(
    ds: &Dataset,
    headers: &HeaderMap,
    seq: u64,
    ext: &str,
    j: serde_json::Value,
) -> ApiResult {
    let tag = conditional::etag(ds.store.dataset_id(), seq, ext);
    let resp = match conditional::check_read(headers, ds.store.dataset_id(), seq, &tag)? {
        conditional::ReadOutcome::NotModified => conditional::not_modified(&tag),
        conditional::ReadOutcome::Send => {
            conditional::with_etag(Json(j).into_response(), &tag, false)
        }
    };
    Ok(with_commit(resp, ds, seq))
}

/// Refuse unknown or repeated selectors when an inferred browse is requested.
fn materialized_selectors(params: &Params, members: &[&str]) -> ApiResult<()> {
    if params.get("inferences").is_none() && params.get("sourceId").is_none() {
        return Ok(());
    }
    if params
        .get("inferences")
        .is_some_and(|value| !matches!(value, "true" | "false" | "1" | "0"))
    {
        return Err(bad("inferences must be true or false"));
    }
    let shared = [
        "graph",
        "imports",
        "mode",
        "at",
        "inferences",
        "sourceId",
        "lang",
        "timeout",
        "branch",
        "nocache",
    ];
    for (key, _) in &params.0 {
        if !shared.contains(&key.as_str()) && !members.contains(&key.as_str()) {
            return Err(bad(format!("unknown inferred browse selector '{key}'")));
        }
        if key != "graph" && params.all(key).len() != 1 {
            return Err(bad(format!("duplicate inferred browse selector '{key}'")));
        }
    }
    Ok(())
}

fn materialized_response(result: ApiResult, inferred: bool) -> ApiResult {
    if !inferred {
        return result;
    }
    let mut response = result.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

fn browse_tagged(
    ds: &Dataset,
    headers: &HeaderMap,
    commit: u64,
    kind: &str,
    body: J,
    inferred: bool,
) -> ApiResult {
    if inferred {
        Ok(with_commit(Json(body).into_response(), ds, commit))
    } else {
        tagged(ds, headers, commit, kind, body)
    }
}

/// `GET /api/v1/datasets/{ds}/ontology/hierarchy`: one level of the class, property or concept
/// hierarchy (item 607): the children of `iri`, or the roots, a page at a time
/// (`limit`, `offset`), with their own numbers of children and parents, and the
/// ancestors of `iri` with `ancestors=true`. `kind`, `scheme`, `deprecated` and `lang`
/// or `Accept-Language` refine it.
pub(super) async fn hierarchy(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let params = Params::from_query(&uri);
    let inferred = params.all("inferences").iter().any(|value| truthy(value))
        || params.get("sourceId").is_some();
    materialized_response(
        hierarchy_read(State(st), Path(name), Extension(p), method, uri, headers).await,
        inferred,
    )
}

pub(super) async fn individuals(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let params = Params::from_query(&uri);
    let inferred = params.all("inferences").iter().any(|value| truthy(value))
        || params.get("sourceId").is_some();
    materialized_response(
        individuals_read(State(st), Path(name), Extension(p), method, uri, headers).await,
        inferred,
    )
}

pub(super) async fn term(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let params = Params::from_query(&uri);
    let inferred = params.all("inferences").iter().any(|value| truthy(value))
        || params.get("sourceId").is_some();
    materialized_response(
        term_read(State(st), Path(name), Extension(p), method, uri, headers).await,
        inferred,
    )
}

async fn hierarchy_read(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    materialized_selectors(
        &params,
        &[
            "kind",
            "iri",
            "scheme",
            "limit",
            "offset",
            "after",
            "ancestors",
            "deprecated",
        ],
    )?;
    let (mut req, fetch, _fetch_guard) = fetching_read(&st, &ds, &p, &method, &params, &headers)?;
    let mut a = browse_args(
        &params,
        &headers,
        &[
            "kind", "iri", "scheme", "limit", "offset", "after", "sourceId",
        ],
        &["ancestors", "deprecated"],
    );
    numbers(&mut a, &["limit", "offset"])?;
    let h = onto::wire::hierarchy_request_of(&a).map_err(|e| bad(e.to_string()))?;
    if fetch.is_some() && (req.inferences || h.after.is_some()) {
        return Err(bad("an inferred hierarchy requires a pinned commit"));
    }
    let opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    blocking(move || {
        let (opts, fetched) = prepare_read(&st, &ds, &mut req, fetch.as_ref(), opts)?;
        let found = ds
            .dataset
            .ontology()
            .hierarchy(&req, &h, &opts)
            .map_err(ontology_error)?;
        let mut j = onto::wire::hierarchy_body(&ds.name, &h, &found);
        if let Some(f) = fetched {
            f.annotate(&mut j);
            return Ok(with_commit(Json(j).into_response(), &ds, found.commit));
        }
        browse_tagged(
            &ds,
            &headers,
            found.commit,
            &tag_format("owl-tree", &req),
            j,
            req.inferences,
        )
    })
    .await
}

/// Named individuals by asserted named type, with bounded keyset pages.
async fn individuals_read(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    materialized_selectors(&params, &["type", "iri", "after", "limit", "untyped"])?;
    let (mut req, fetch, _fetch_guard) = fetching_read(&st, &ds, &p, &method, &params, &headers)?;
    let mut a = browse_args(
        &params,
        &headers,
        &["type", "iri", "after", "limit", "sourceId"],
        &["untyped"],
    );
    numbers(&mut a, &["limit"])?;
    let q = onto::wire::individuals_request_of(&a).map_err(|e| bad(e.to_string()))?;
    if fetch.is_some() && req.inferences {
        return Err(bad("this read cannot fetch imports with inferences"));
    }
    let opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    blocking(move || {
        let (opts, fetched) = prepare_read(&st, &ds, &mut req, fetch.as_ref(), opts)?;
        let found = ds
            .dataset
            .ontology()
            .individuals(&req, &q, &opts)
            .map_err(ontology_error)?;
        let mut j = onto::wire::individuals_body(&ds.name, &found);
        if let Some(f) = fetched {
            f.annotate(&mut j);
            return Ok(with_commit(Json(j).into_response(), &ds, found.commit));
        }
        browse_tagged(
            &ds,
            &headers,
            found.commit,
            &tag_format("owl-individuals", &req),
            j,
            req.inferences,
        )
    })
    .await
}

/// Read existing kept state only. Availability changes without a data commit,
/// so every handler response is no-store and bypasses commit-only conditional GET.
pub(super) async fn kept_classification(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let answer: ApiResult = async {
        let ds = dataset(&st, &name)?;
        let params = Params::from_query(&uri);
        let allowed = [
            "graph",
            "imports",
            "mode",
            "at",
            "part",
            "about",
            "offset",
            "limit",
            "resultId",
            "lang",
            "timeout",
            "branch",
            "assertions",
            "elOnly",
            "justify",
        ];
        for (key, _) in &params.0 {
            if !allowed.contains(&key.as_str()) {
                return Err(bad(format!("unknown selector '{key}'")));
            }
            if key != "graph" && params.all(key).len() != 1 {
                return Err(bad(format!("duplicate selector '{key}'")));
            }
        }
        for key in ["assertions", "elOnly"] {
            if let Some(value) = params.get(key)
                && !matches!(value, "true" | "false")
            {
                return Err(bad(format!("{key}: true or false")));
            }
        }
        let (mut req, fetch, _fetch_guard) =
            fetching_read(&st, &ds, &p, &method, &params, &headers)?;
        let justify = params.get("justify").map(str::to_owned);
        if justify.is_some() && (fetch.is_some() || method != axum::http::Method::GET) {
            return Err(bad("justify requires GET with an exact existing revision"));
        }
        let mut a = browse_args(
            &params,
            &headers,
            &["part", "about", "offset", "limit", "resultId"],
            &["assertions", "elOnly"],
        );
        numbers(&mut a, &["offset", "limit"])?;
        let query = onto::wire::kept_query_of(&a).map_err(ontology_error)?;
        query.validate(&req).map_err(ontology_error)?;
        let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
        let (cancel, _guard) = cancel_on_drop();
        opts.cancel = Some(cancel);
        blocking(move || {
            let (opts, fetched) = prepare_read(&st, &ds, &mut req, fetch.as_ref(), opts)?;
            let handle = ds.dataset.ontology();
            let (found, support) = if let Some(iri) = justify {
                let (found, support) = handle
                    .justify_kept(&req, &query, &iri, &opts)
                    .map_err(ontology_error)?;
                (found, Some(support))
            } else {
                (
                    handle
                        .kept_classification(&req, &query, &opts)
                        .map_err(ontology_error)?,
                    None,
                )
            };
            let mut body = onto::wire::kept_body(&ds.name, &found).map_err(ontology_error)?;
            if let Some(support) = support {
                body["justification"] = json!(support);
            }
            if let Some(f) = fetched {
                f.annotate(&mut body);
            }
            Ok(with_commit(Json(body).into_response(), &ds, found.commit))
        })
        .await
    }
    .await;
    let mut response = answer.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// The download formats of `GET /api/v1/datasets/{ds}/ontology/term`.
fn term_format(f: &str) -> ApiResult<Option<(oxrdfio::RdfFormat, &'static str, &'static str)>> {
    use oxrdfio::RdfFormat;
    Ok(Some(match f {
        "json" => return Ok(None),
        "ttl" | "turtle" => (RdfFormat::Turtle, "text/turtle; charset=utf-8", "ttl"),
        "nt" | "ntriples" => (
            RdfFormat::NTriples,
            "application/n-triples; charset=utf-8",
            "nt",
        ),
        "rdfxml" | "owl" => (
            RdfFormat::RdfXml,
            "application/rdf+xml; charset=utf-8",
            "rdf",
        ),
        "jsonld" => (
            RdfFormat::JsonLd {
                profile: oxrdfio::JsonLdProfileSet::empty(),
            },
            "application/ld+json; charset=utf-8",
            "jsonld",
        ),
        "ofn" => (
            RdfFormat::NTriples,
            "text/owl-functional; charset=utf-8",
            "ofn",
        ),
        f => {
            return Err(bad(format!(
                "format must be json, ttl, nt, rdfxml, jsonld or ofn, not '{f}'"
            )));
        }
    }))
}

/// A file name for an entity's download: its short form or local name, made safe.
fn download_name(t: &onto::browse::TermPage, ext: &str) -> String {
    let base = t.name.short_form.clone().unwrap_or_else(|| {
        t.name
            .iri
            .rsplit(['/', '#'])
            .next()
            .unwrap_or("term")
            .to_string()
    });
    let safe: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(
        "{}.{ext}",
        if safe.is_empty() { "term".into() } else { safe }
    )
}

/// `GET /api/v1/datasets/{ds}/ontology/term?iri=IRI`: what the graphs read say about one entity
/// without reading the whole ontology: its statements with their annotations, the
/// axioms they map to, the axioms of other entities that mention it, the statements
/// that point at it, and the labels of every IRI used. `format` downloads the triples
/// about it in Turtle, N-Triples, RDF/XML or JSON-LD, or its axioms in functional-style
/// syntax.
async fn term_read(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: axum::http::Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    materialized_selectors(&params, &["iri", "mentions", "incoming", "format"])?;
    let (mut req, fetch, _fetch_guard) = fetching_read(&st, &ds, &p, &method, &params, &headers)?;
    let mut a = browse_args(
        &params,
        &headers,
        &["iri", "mentions", "incoming", "sourceId"],
        &[],
    );
    numbers(&mut a, &["mentions", "incoming"])?;
    let t = onto::wire::term_request_of(&a).map_err(|e| bad(e.to_string()))?;
    if fetch.is_some() && req.inferences {
        return Err(bad("this read cannot fetch imports with inferences"));
    }
    let format = term_format(params.get("format").unwrap_or("json"))?;
    if req.inferences && format.is_some() {
        return Err(bad("materialized term reads require JSON source metadata"));
    }
    let opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    let direct = super::jsonld::Direct::current(None);
    blocking(move || {
        let (opts, fetched) = prepare_read(&st, &ds, &mut req, fetch.as_ref(), opts)?;
        let page = ds
            .dataset
            .ontology()
            .term(&req, &t, &opts)
            .map_err(ontology_error)?;
        let r = renderer(&ds);
        let Some((fmt, mime, ext)) = format else {
            let mut j = onto::wire::term_body(&ds.name, &page, &r);
            if let Some(f) = fetched {
                f.annotate(&mut j);
                return Ok(with_commit(Json(j).into_response(), &ds, page.commit));
            }
            return browse_tagged(
                &ds,
                &headers,
                page.commit,
                &tag_format("owl-term", &req),
                j,
                req.inferences,
            );
        };
        let body: Vec<u8> = if ext == "ofn" {
            let header = owl::Header::default();
            owl::ofn::document(&r, &header, page.axioms.iter().map(|(a, _)| a)).into_bytes()
        } else if matches!(fmt, RdfFormat::JsonLd { .. })
            && let Some(direct) = direct
        {
            direct.triples(page.quads.iter().cloned().map(oxrdf::Triple::from))?;
            Vec::new()
        } else {
            let mut ser = sparkles::io::with_prefixes(
                oxrdfio::RdfSerializer::from_format(fmt),
                ds.store.prefixes(),
            )
            .for_writer(Vec::new());
            for q in &page.quads {
                ser.serialize_triple(oxrdf::TripleRef::new(
                    q.subject.as_ref(),
                    q.predicate.as_ref(),
                    q.object.as_ref(),
                ))
                .map_err(|e| ApiError::from(sparkles::Error::from(e)))?;
            }
            ser.finish()
                .map_err(|e| ApiError::from(sparkles::Error::from(e)))?
        };
        let resp = (
            [
                (header::CONTENT_TYPE, mime.to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{}\"", download_name(&page, ext)),
                ),
            ],
            body,
        )
            .into_response();
        Ok(with_commit(resp, &ds, page.commit))
    })
    .await
}

mod external;
#[cfg(test)]
mod tests;

/// `POST /api/v1/datasets/{ds}/ontology/classify`: the OWL 2 EL classification of the ontology (spec
/// F24), with the members of the ontology read and `assertions` (true by default),
/// `about`, `nodes`,
/// `limit`, `offset`, `threads`, `partial` and `expansion`. `target` writes the taxonomy
/// to that named graph in one commit, as an edit does, with `message`, a dry run and
/// `If-Match`. `format=ofn` answers the taxonomy as a functional-style document. `at`
/// classifies a past state without replacing the head's kept result, and is refused
/// with `target`, since a write applies to the head.
pub(super) async fn classify(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let o = classify_object(
        &bytes,
        params.has("projection"),
        &[
            "graph",
            "imports",
            "mode",
            "inferences",
            "justify",
            "engine",
            "assertions",
            "elOnly",
            "target",
            "message",
            "about",
            "nodes",
            "limit",
            "offset",
            "threads",
            "partial",
            "strict",
            "expansion",
            "projection",
            "lang",
        ],
    )?;
    let req = dataset_only(request_body(&o, request_of(&st, &ds, &params)?)?)?;
    let flag_or = |k: &str, default: bool| -> ApiResult<bool> {
        match o.get(k) {
            None | Some(J::Null) => Ok(params.get(k).map_or(default, truthy)),
            Some(J::Bool(b)) => Ok(*b),
            Some(_) => Err(bad(format!("{k}: true or false"))),
        }
    };
    if let Some(goal) = o.get("justify") {
        if o.keys().any(|k| {
            !matches!(
                k.as_str(),
                "justify" | "assertions" | "graph" | "imports" | "mode"
            )
        }) || params.0.iter().any(|(k, _)| {
            !matches!(
                k.as_str(),
                "graph"
                    | "mode"
                    | "branch"
                    | "timeout"
                    | "at"
                    | "imports"
                    | "assertions"
                    | "minCommit"
                    | "minCommitWait"
            )
        }) {
            return Err(bad(
                "justify takes only an ontology selector and assertions",
            ));
        }
        if let Some(response) = sparkles_runtime::replication::admin::enforce_min_commit_wait(
            &st, &name, &params, &headers,
        )
        .await
        {
            return Ok(response);
        }
        let goal = onto::wire::axiom_of(
            goal,
            "justify",
            &ds.dataset.prefixes().into_iter().collect::<Vec<_>>(),
        )?;
        let assertions = flag_or("assertions", true)?;
        let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
        let (cancel, _guard) = cancel_on_drop();
        opts.cancel = Some(cancel);
        return no_store(
            blocking(move || {
                let body = ds
                    .dataset
                    .ontology()
                    .justification_body(&ds.name, &req, &goal, assertions, &opts)?;
                let commit = body["commit"].as_u64().unwrap();
                Ok(with_commit(Json(body).into_response(), &ds, commit))
            })
            .await,
        );
    }
    let flag = |k: &str| flag_or(k, false);
    let number = |k: &str, default: usize, min: usize, max: usize| -> ApiResult<usize> {
        let v = match o.get(k) {
            None | Some(J::Null) => match params.get(k) {
                None => return Ok(default),
                Some(v) => v.parse::<u64>().ok(),
            },
            Some(v) => v.as_u64(),
        };
        v.map(|n| n as usize)
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| bad(format!("{k}: an integer from {min} to {max}")))
    };
    let text = |k: &str| -> ApiResult<Option<String>> {
        match o.get(k) {
            None | Some(J::Null) => Ok(params.get(k).map(str::to_string)),
            Some(J::String(v)) => Ok(Some(v.clone())),
            Some(_) => Err(bad(format!("{k}: a string"))),
        }
    };
    if params.all("elOnly").len() > 1 {
        return Err(bad("duplicate selector 'elOnly'"));
    }
    if params.has("elOnly") && o.get("elOnly").is_some_and(|v| !v.is_null()) {
        return Err(bad("'elOnly' appears in both query and body"));
    }
    if let Some(value) = params.get("elOnly")
        && !matches!(value, "true" | "false")
    {
        return Err(bad("elOnly: true or false"));
    }
    let about = text("about")?.map(|a| a.trim_start_matches('<').trim_end_matches('>').to_string());
    let c = ClassifyRequest {
        // the whole ontology by default, the terminology alone with `assertions=false`
        assertions: flag_or("assertions", true)?,
        threads: number("threads", 0, 0, 1024)?,
        target: text("target")?.map(|g| graph_ref(&g)).transpose()?,
        message: text("message")?
            .as_deref()
            .map(sparkles::annotations::validate_user_message)
            .transpose()?
            .flatten()
            .map(|message| message.to_string()),
        about: about.clone(),
        el_only: flag("elOnly")?,
        partial: flag("partial")?,
        strict: flag("strict")?,
        skip_coverage: false,
        expansion: expansion_of(text("expansion")?.as_deref()).map_err(ontology_error)?,
    };
    let projection =
        onto::wire::projection_of(text("projection")?.as_deref()).map_err(ontology_error)?;
    if projection.is_some() {
        let allowed = [
            "projection",
            "about",
            "nodes",
            "limit",
            "offset",
            "threads",
            "partial",
            "strict",
            "expansion",
            "target",
            "message",
            "lang",
            "format",
            "graph",
            "imports",
            "mode",
            "inferences",
            "assertions",
            "elOnly",
            "at",
            "timeout",
            "branch",
            "minCommit",
            "minCommitWait",
        ];
        for (key, _) in &params.0 {
            if !allowed.contains(&key.as_str()) {
                return Err(bad(format!("unknown selector '{key}'")));
            }
            if key != "graph" && params.all(key).len() > 1 {
                return Err(bad(format!("duplicate selector '{key}'")));
            }
            if params.has(key) && o.get(key).is_some_and(|v| !v.is_null()) {
                return Err(bad(format!("'{key}' appears in both query and body")));
            }
        }
        for key in [
            "inferences",
            "assertions",
            "elOnly",
            "nodes",
            "partial",
            "strict",
        ] {
            if params
                .get(key)
                .is_some_and(|value| !matches!(value, "true" | "false"))
            {
                return Err(bad(format!("{key}: true or false")));
            }
        }
    }
    let mut display = browse_args(&params, &headers, &[], &[]);
    if let Some(lang) = o.get("lang").filter(|v| !v.is_null()) {
        display.insert("lang".into(), lang.clone());
    }
    let q = ClassifyQuery {
        projection,
        languages: onto::wire::languages_of(&display).map_err(ontology_error)?,
        about,
        nodes: flag("nodes")?,
        limit: number("limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?,
        offset: number("offset", 0, 0, usize::MAX)?,
    };
    let ofn = match params.get("format") {
        None | Some("json") => false,
        Some("ofn") => true,
        Some(f) => return Err(bad(format!("format must be json or ofn, not '{f}'"))),
    };
    q.validate_projection(
        c.target.is_some(),
        ofn,
        params.has("lang") || o.get("lang").is_some_and(|v| !v.is_null()),
    )
    .map_err(ontology_error)?;
    if c.partial && ofn {
        return Err(bad(
            "format=ofn has no place to say that an answer is partial: leave out 'partial' or 'format'",
        ));
    }
    let external = match o.get("engine") {
        None => false,
        Some(J::String(e)) if e == "external" => true,
        _ => return Err(bad("engine must be external when supplied")),
    };
    if external
        && (ofn
            || c.threads != 0
            || o.contains_key("expansion")
            || params.has("expansion")
            || c.el_only
            || c.partial
            || c.strict
            || q.projection.is_some()
            || q.nodes
            || c.about.is_some())
    {
        return Err(bad(
            "external DL takes graph selectors, assertions and an optional target",
        ));
    }
    let writes = c.target.is_some();
    if writes && ofn {
        return Err(bad(
            "format=ofn answers a classification without a write: leave out 'target' or 'format'",
        ));
    }
    // the route table admits readers, so a run that writes its taxonomy checks write here
    if writes
        && let Some(denied) = sparkles_runtime::auth::dataset_denial(
            &st,
            &p,
            &headers,
            &name,
            sparkles_runtime::auth::Level::Write,
            Endpoint::Update,
        )
    {
        return Ok(denied);
    }
    // body_write_options checks read-only mode after parsing the preview.
    if writes {
        history::reject_at(&params)?;
        if let Some(fenced) = sparkles_runtime::replication::admin::check_write_fenced(&st, &name) {
            return Ok(fenced);
        }
    } else if let Some(response) =
        sparkles_runtime::replication::admin::enforce_min_commit_wait(&st, &name, &params, &headers)
            .await
    {
        return Ok(response);
    }
    let endpoint = if writes {
        Endpoint::Update
    } else {
        Endpoint::Query
    };
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, endpoint);
    let restricted = opts.graphs.is_some();
    let wanted = receipt_wanted(&params, &headers);
    let mut dry = None;
    let mut timeout = None;
    // a client that goes away stops the run
    let (cancel, cancel_guard) = cancel_on_drop();
    let mut _cancel_on_drop = Some(cancel_guard);
    opts.cancel = Some(cancel);
    if writes {
        let (mut wopts, cancel) = body_write_options(&st, &params, &headers, Some(&p))?;
        _cancel_on_drop = Some(cancel);
        wopts.opts.graphs = opts.graphs.clone();
        if wopts.opts.precondition.is_none() {
            wopts.opts.precondition =
                conditional::write_precondition(&headers, ds.store.dataset_id(), &Target::Dataset);
        }
        let d = wopts
            .opts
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
                    &wopts.opts,
                )
            })
            .transpose()?;
        let (wopts, t) = wopts.start();
        dry = d.map(|request| request.started(&wopts));
        timeout = t;
        opts.cancel = wopts.cancel.clone();
        opts.deadline = wopts.deadline;
        opts.timeout = None;
        opts.write = wopts;
    }
    blocking(move || {
        if external {
            let r = ds
                .dataset
                .ontology()
                .external_classification(&req, &c, &opts, external::run);
            return match (r, dry) {
                (Err(Error::DryRun(preview)), Some(d)) => Ok(d.respond(&ds, &preview)),
                (Err(e), _) if writes => Err(write_error(e, restricted)),
                (Err(e), _) => Err(ontology_error(e)),
                (Ok((body, Some(e))), _) => Ok(write_response(
                    &ds,
                    StatusCode::OK,
                    Some(body),
                    &e.receipt,
                    wanted,
                    restricted,
                )),
                (Ok((body, None)), _) => {
                    let commit = body["commit"].as_u64().unwrap();
                    Ok(with_commit(Json(body).into_response(), &ds, commit))
                }
            };
        }
        let r = ds.dataset.ontology().classify(&req, &c, &opts);
        let out = match (r, dry) {
            (Err(Error::DryRun(preview)), Some(d)) => return Ok(d.respond(&ds, &preview)),
            (Err(e @ Error::Invalid(_)), _) => return Err(ontology_error(e)),
            (r, _) if writes => r.map_err(|e| write_error(e, restricted))?,
            (r, _) => r.map_err(ontology_error)?,
        };
        let rend = renderer(&ds);
        let seq = out.opened.snapshot.commit;
        if ofn {
            let axioms = out.classification.taxonomy.axioms();
            let doc = owl::ofn::document(&rend, &owl::Header::default(), axioms.iter());
            let resp = (
                [(header::CONTENT_TYPE, "text/owl-functional; charset=utf-8")],
                doc,
            )
                .into_response();
            return Ok(with_commit(resp, &ds, seq));
        }
        let body = classify_body(&ds.name, &out, &req, &rend, &q).map_err(|e| match e {
            Error::NotFound(m) => err_code(StatusCode::NOT_FOUND, "not-found", m),
            e => ontology_error(e),
        })?;
        match &out.written {
            Some(w) => Ok(write_response(
                &ds,
                StatusCode::OK,
                Some(body),
                &w.receipt,
                wanted,
                restricted,
            )),
            None => Ok(with_commit(Json(body).into_response(), &ds, seq)),
        }
    })
    .await
    .map_err(|e| with_timeout(e, timeout))
}

/// One sequential worker for already open persistent datasets. Keep weak
/// references so a queued warmup never pins a detached dataset.
pub(super) fn warm_search(st: &Arc<AppState>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let datasets: Vec<_> = st
        .datasets_and_branches()
        .iter()
        .filter(|d| {
            d.kind == sparkles_runtime::state::DbType::Persistent && !d.store.snapshot().is_empty()
        })
        .map(Arc::downgrade)
        .collect();
    if datasets.is_empty() {
        return;
    }
    let state = Arc::downgrade(st);
    runtime.spawn_blocking(move || {
        for dataset in datasets {
            let Some(st) = state.upgrade() else { break };
            if st.phase() == sparkles_runtime::obs::Phase::Draining {
                break;
            }
            let Some(ds) = dataset.upgrade() else {
                continue;
            };
            let opts = sparkles::sparql::QueryOptions {
                timeout: Some(std::time::Duration::from_secs(30)),
                max_memory_bytes: Some(512 << 20),
                pool: st.catalog.pool().cloned(),
                ..Default::default()
            };
            if let Err(e) = ds.dataset.ontology().warm_search(&opts) {
                tracing::debug!(dataset = %ds.name, "entity index warmup stopped: {e}");
            }
        }
    });
}

pub(super) async fn iri_policy(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    history::reject_at(&params)?;
    if params.all("graph").len() > 1 {
        return Err(bad("select at most one graph"));
    }
    let graph = params.get("graph").map(graph_ref).transpose()?;
    no_store(
        blocking(move || {
            let policies = sparkles_runtime::resources::mint::policies(
                &st,
                &ds,
                &p,
                graph.as_ref().map(GraphRef::as_str),
            )?;
            Ok(Json(policies).into_response())
        })
        .await,
    )
}
