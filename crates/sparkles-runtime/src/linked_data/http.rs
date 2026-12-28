//! HTTP routes for C32 server-local linked-data publishing.
//!
//! Routes:
//! * `GET /ld` — IRI lookup and content negotiation (`?iri=...`). Slash IRIs answer
//!   `303 See Other` to `/ld/doc` with `Vary: Accept`; hash IRIs answer `200 OK` directly.
//! * `GET /ld/doc` — Direct representation endpoint (`?iri=...&format=...`), always
//!   answering `200 OK` with `Vary: Accept`, `Link` alternates and bounded HTML or RDF.
//! * `GET /ld/ns/{prefix}` and `GET /ld/ns/{prefix}/{*local}` — Path-based resolution
//!   under a hosted namespace prefix, applying the same 303/200 and ACL rules as `/ld`.
//! * `GET /api/v1/server/catalog/resources/{id}/recipes` (wired in `resources::http`) — Server-admin export
//!   of PURL / w3id Apache `.htaccess` redirection recipes.

use super::{
    ChargedLimitedWriter, Format, LookupOutcome, LookupTarget, MemoryCharge, bad, docs, html,
    negotiate_format, not_found, ols, publication, recipes, resolve_and_describe, search,
    serialize_rdf, valid_local_part, valid_lookup_iri,
};
use crate::auth::Principal;
use crate::http::{ApiError, ApiResult, Params, blocking, err_code};
use crate::state::AppState;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use sparkles::history::Resolved;
use std::sync::Arc;

type St = State<Arc<AppState>>;

tokio::task_local! {
    /// The HTTP form layer can consume a description before its triples are released.
    /// Capture its writer in the request task before crossing to the blocking pool.
    pub static JSONLD: Arc<dyn Fn(&super::Description) -> ApiResult<()> + Send + Sync>;
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/ld", get(resolve_query))
        .route("/ld/doc", get(document))
        .route("/ld/search", get(catalog_search))
        .route("/ld/resources/{id}/doc", get(resource_document))
        .route("/api/v1/datasets/{ds}/ontology/doc", get(ontology_document))
        .route("/ols4/api", get(ols_root))
        .route("/ols4/api/search", get(ols_search))
        .route("/ols4/api/select", get(ols_search))
        .route("/ols4/api/suggest", get(ols_suggest))
        .route("/ols4/api/ontologies", get(ols_ontologies))
        .route("/ols4/api/ontologies/{id}", get(ols_ontology))
        .route("/ols4/api/ontologies/{id}/terms", get(ols_term_list))
        .route("/ols4/api/ontologies/{id}/terms/{iri}", get(ols_term))
        .route(
            "/ols4/api/ontologies/{id}/terms/{iri}/{relation}",
            get(ols_related),
        )
        .route("/ld/ns/{prefix}", get(resolve_ns_root))
        .route("/ld/ns/{prefix}/", get(resolve_ns_root))
        .route("/ld/ns/{prefix}/{*local}", get(resolve_ns_local))
}

/// The parameters that a redirect and the links to other representations keep: those of
/// DESCRIBE, and those that select a JSON-LD form.
const DESCRIBE_PARAMS: [&str; 8] = [
    "describe",
    "describe-labels",
    "describe-reifiers",
    "describe-max-triples",
    "describe-max-depth",
    "jsonld",
    "jsonld-context",
    "jsonld-frame",
];

fn describe_extra(params: &Params) -> Vec<(String, String)> {
    params
        .0
        .iter()
        .filter(|(k, _)| DESCRIBE_PARAMS.contains(&k.as_str()))
        .cloned()
        .collect()
}

/// Combine all `Accept` header fields per RFC 9110 §5.3.
fn combined_accept(headers: &HeaderMap) -> Option<String> {
    let vals: Vec<&str> = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!vals.is_empty()).then(|| vals.join(", "))
}

fn pick_format(params: &Params, headers: &HeaderMap) -> Result<Format, Box<Response>> {
    if let Some(f) = params.get("format") {
        return Format::from_param(f).ok_or_else(|| {
            Box::new(
                err_code(
                    StatusCode::BAD_REQUEST,
                    "unknown-format",
                    format!(
                        "unknown format '{f}': expected html, turtle, jsonld, rdfxml or ntriples"
                    ),
                )
                .into_response(),
            )
        });
    }
    let accept = combined_accept(headers);
    negotiate_format(accept.as_deref()).ok_or_else(|| {
        let mut resp = err_code(
            StatusCode::NOT_ACCEPTABLE,
            "not-acceptable",
            "no supported representation matches Accept (supported: text/html, text/turtle, application/ld+json, application/rdf+xml, application/n-triples)",
        )
        .into_response();
        resp.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept"));
        Box::new(resp)
    })
}

fn parse_at(params: &Params) -> ApiResult<Option<sparkles::history::At>> {
    match params.get("at") {
        None => Ok(None),
        Some(raw) => raw.parse::<sparkles::history::At>().map(Some).map_err(|e| {
            err_code(
                StatusCode::BAD_REQUEST,
                "invalid-at",
                format!("invalid at selector {raw:?}: {e}"),
            )
        }),
    }
}

fn link_header(
    iri: &str,
    version: Option<&str>,
    at: Option<&str>,
    extra: &[(String, String)],
) -> String {
    Format::ALL
        .iter()
        .map(|fmt| {
            let u = html::doc_url(iri, *fmt, version, at, extra);
            format!("<{u}>; rel=\"alternate\"; type=\"{}\"", fmt.essence())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Live original URI for a historical linked-data response, stripping both `at` and
/// `version`. Returns `None` when the request IRI itself selected a catalog version
/// (exact or slash version prefix) or when stripping `at`/`version` would leave the URI
/// unchanged.
fn live_original_uri(uri: &Uri, iri_pinned_version: bool) -> Option<String> {
    if iri_pinned_version {
        return None;
    }
    let query_raw = uri.query().unwrap_or("");
    let filtered: Vec<&str> = query_raw
        .split('&')
        .filter(|kv| {
            !kv.is_empty() && !matches!(kv.split('=').next(), Some("at") | Some("version"))
        })
        .collect();
    let original = if filtered.is_empty() {
        uri.path().to_string()
    } else {
        format!("{}?{}", uri.path(), filtered.join("&"))
    };
    let current = match uri.query() {
        Some(q) if !q.is_empty() => format!("{}?{q}", uri.path()),
        _ => uri.path().to_string(),
    };
    (original != current).then_some(original)
}

/// Response buffer owner attached to [`Bytes::from_owner`] so the rendered allocation's
/// [`MemoryCharge`] (and [`PoolGrant`]) remains live until every `Bytes` frame or slice
/// referencing the buffer is dropped, even after the HTTP body stream ends.
struct ChargedBytes {
    // Declared before `_charge` so the heap allocation frees before releasing the charge.
    buf: Vec<u8>,
    _charge: MemoryCharge,
}

impl AsRef<[u8]> for ChargedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.buf
    }
}

enum RenderedBody {
    Rdf(Vec<u8>),
    Html(String),
}

struct RenderedDocument {
    iri: String,
    body: RenderedBody,
    truncated: bool,
    resolved_history: Option<Resolved>,
    iri_pinned_version: bool,
    memory_charge: MemoryCharge,
    license_warning: super::Warning,
}

enum RenderedOutcome {
    Redirect {
        iri: String,
        license_warning: super::Warning,
    },
    Document(RenderedDocument),
}

fn build_document_response(
    doc: RenderedDocument,
    format: Format,
    uri: &Uri,
    version_param: Option<&str>,
    at_param: Option<&str>,
    extra: &[(String, String)],
) -> Response {
    let (is_html, buf) = match doc.body {
        RenderedBody::Rdf(bytes) => (false, bytes),
        RenderedBody::Html(html_body) => (true, html_body.into_bytes()),
    };
    let bytes = Bytes::from_owner(ChargedBytes {
        buf,
        _charge: doc.memory_charge,
    });
    let body = Body::from(bytes);
    let mut resp = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, format.media_type())],
        body,
    )
        .into_response();
    if is_html {
        let h = resp.headers_mut();
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(html::HTML_CSP),
        );
        h.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
    }

    let h = resp.headers_mut();
    h.insert(header::VARY, HeaderValue::from_static("Accept"));
    let mut links = link_header(&doc.iri, version_param, at_param, extra);
    if doc.truncated {
        h.insert(
            crate::http::describe::SPARKLES_DESCRIBE_TRUNCATED,
            HeaderValue::from_static("true"),
        );
    }

    if let Some(resolved) = &doc.resolved_history {
        if let Ok(v) = HeaderValue::from_str(&resolved.at.to_string()) {
            h.insert("sparkles-at", v);
        }
        h.insert("sparkles-head", resolved.head.into());
        if resolved.historical {
            let t = std::time::UNIX_EPOCH
                + std::time::Duration::from_millis(resolved.commit.timestamp_ms.max(0) as u64);
            if let Ok(v) = HeaderValue::from_str(&httpdate::fmt_http_date(t)) {
                h.insert("memento-datetime", v);
            }
            if let Some(orig) = live_original_uri(uri, doc.iri_pinned_version) {
                links.push_str(&format!(", <{orig}>; rel=\"original\""));
            }
        }
    }

    if let Ok(v) = HeaderValue::from_str(&links) {
        h.insert(header::LINK, v);
    }

    doc.license_warning.response(resp)
}

async fn handle_lookup(
    st: Arc<AppState>,
    principal: Principal,
    uri: Uri,
    headers: HeaderMap,
    target: LookupTarget,
    redirect_slash: bool,
) -> ApiResult<Response> {
    // Validate every target-independent request parameter BEFORE reading the catalog so
    // private prefixes and absent prefixes answer identically.
    let params = Params::from_query(&uri);
    let format = match pick_format(&params, &headers) {
        Ok(f) => f,
        Err(resp) => return Ok(*resp),
    };
    let at = parse_at(&params)?;
    crate::http::describe::validate_params(&params)?;
    match &target {
        LookupTarget::Iri(iri) if !valid_lookup_iri(iri) => {
            return Err(err_code(
                StatusCode::BAD_REQUEST,
                "invalid-iri",
                "iri must be a valid absolute IRI",
            ));
        }
        LookupTarget::Namespace {
            local: Some(loc), ..
        } if !loc.is_empty() && !valid_local_part(loc) => {
            return Err(err_code(
                StatusCode::BAD_REQUEST,
                "invalid-iri",
                "iri must be a valid absolute IRI",
            ));
        }
        _ => {}
    }

    let version_param = params.get("version").map(str::to_string);
    let at_param = params.get("at").map(str::to_string);
    let extra = describe_extra(&params);
    let max_result_bytes = st.limits.max_result_bytes;
    let jsonld = JSONLD.try_with(Arc::clone).ok();

    // Capture the admitted query memory pool grant on the async request task before
    // crossing into `spawn_blocking`, where Tokio task-locals are absent.
    let grant = crate::server_memory::current_grant();

    let (st_c, p_c, ver_c, at_str_c, extra_c, params_c) = (
        st.clone(),
        principal,
        version_param.clone(),
        at_param.clone(),
        extra.clone(),
        params.clone(),
    );
    let rendered = blocking(move || {
        let catalog = st_c.resources.read().map_err(|e| {
            tracing::warn!(target: "sparkles::linked_data::http", "linked-data catalog read failed: {e:?}");
            err_code(
                StatusCode::SERVICE_UNAVAILABLE,
                "catalog-unreadable",
                "resource catalog is temporarily unavailable",
            )
        })?;
        match resolve_and_describe(
            &st_c,
            &p_c,
            &catalog,
            target,
            ver_c.as_deref(),
            at,
            &params_c,
            grant,
            redirect_slash,
        )? {
            LookupOutcome::Redirect {
                iri,
                license_warning,
            } => Ok(RenderedOutcome::Redirect {
                iri,
                license_warning,
            }),
            LookupOutcome::Document(mut desc) => {
                // Serialize RDF or render HTML on the blocking thread while `desc`
                // charges the output buffer against the shared request memory budget and
                // pool grant.
                let body = match format.rdf_format() {
                    Some(oxrdfio::RdfFormat::JsonLd { .. }) if let Some(write) = jsonld => {
                        write(&desc)?;
                        RenderedBody::Rdf(Vec::new())
                    }
                    Some(rdf_fmt) => {
                        RenderedBody::Rdf(serialize_rdf(&mut desc, rdf_fmt, max_result_bytes)?)
                    }
                    None => RenderedBody::Html(
                        html::render(
                            &mut desc,
                            ver_c.as_deref(),
                            at_str_c.as_deref(),
                            &extra_c,
                            max_result_bytes,
                        )
                        .map_err(ApiError::from)?,
                    ),
                };
                // Drop the input triples/QueryResult (including any retained historical
                // snapshot) and release their charges, keeping the rendered body buffer
                // capacity charged inside `memory_charge` until the response `Bytes` drop.
                let super::Description {
                    iri,
                    triples,
                    truncated,
                    resolved_history,
                    iri_pinned_version,
                    mut memory_charge,
                    retained_triples_bytes,
                    retained_snapshot_bytes,
                    license_warning,
                    ..
                } = *desc;
                drop(triples);
                memory_charge.clear_external();
                memory_charge
                    .release(retained_triples_bytes.saturating_add(retained_snapshot_bytes));
                Ok(RenderedOutcome::Document(RenderedDocument {
                    iri,
                    body,
                    truncated,
                    resolved_history,
                    iri_pinned_version,
                    memory_charge,
                    license_warning,
                }))
            }
        }
    })
    .await?;

    match rendered {
        RenderedOutcome::Redirect {
            iri,
            license_warning,
        } => {
            let location = html::doc_url(
                &iri,
                format,
                version_param.as_deref(),
                at_param.as_deref(),
                &extra,
            );
            let mut resp = StatusCode::SEE_OTHER.into_response();
            let h = resp.headers_mut();
            if let Ok(v) = HeaderValue::from_str(&location) {
                h.insert(header::LOCATION, v);
            }
            h.insert(header::VARY, HeaderValue::from_static("Accept"));
            Ok(license_warning.response(resp))
        }
        RenderedOutcome::Document(doc) => Ok(build_document_response(
            doc,
            format,
            &uri,
            version_param.as_deref(),
            at_param.as_deref(),
            &extra,
        )),
    }
}

/// `GET /ld?iri=...`: content-negotiated IRI lookup with 303 for slash IRIs.
async fn resolve_query(
    State(st): St,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let params = Params::from_query(&uri);
    let Some(iri) = params.get("iri").map(str::to_string) else {
        return Err(err_code(
            StatusCode::BAD_REQUEST,
            "missing-iri",
            "query parameter 'iri' is required",
        ));
    };
    handle_lookup(st, p, uri, headers, LookupTarget::Iri(iri), true).await
}

/// `GET /ld/doc?iri=...`: direct representation endpoint (200 OK, never 303).
async fn document(
    State(st): St,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let params = Params::from_query(&uri);
    let Some(iri) = params.get("iri").map(str::to_string) else {
        return Err(err_code(
            StatusCode::BAD_REQUEST,
            "missing-iri",
            "query parameter 'iri' is required",
        ));
    };
    handle_lookup(st, p, uri, headers, LookupTarget::Iri(iri), false).await
}

/// `GET /ld/ns/{prefix}`: resolve the namespace root for hosted `prefix`.
async fn resolve_ns_root(
    State(st): St,
    Path(prefix): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    handle_lookup(
        st,
        p,
        uri,
        headers,
        LookupTarget::Namespace {
            prefix,
            local: None,
        },
        true,
    )
    .await
}

/// `GET /ld/ns/{prefix}/{*local}`: resolve `<namespace_iri><local>` for hosted `prefix`.
async fn resolve_ns_local(
    State(st): St,
    Path((prefix, local)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    handle_lookup(
        st,
        p,
        uri,
        headers,
        LookupTarget::Namespace {
            prefix,
            local: Some(local),
        },
        true,
    )
    .await
}

fn default_base_url(st: &AppState, headers: &HeaderMap) -> String {
    if let Some(public) = crate::auth::public_url(st) {
        return public;
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|h| !h.is_empty() && !h.chars().any(|c| c.is_control() || c.is_whitespace()))
        .unwrap_or("localhost:3030");
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| matches!(*s, "http" | "https"))
        .unwrap_or("http");
    format!("{scheme}://{host}")
}

/// `GET /api/v1/server/catalog/resources/{id}/recipes`: export PURL or w3id redirection rules for a hosted
/// vocabulary resource that the caller's catalog grants show.
pub async fn recipes(
    State(st): St,
    Path(id): Path<String>,
    Extension(principal): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    st.resources.grants.view(&principal).reads(&id)?;
    let params = Params::from_query(&uri);
    let kind = match params.get("kind") {
        None => recipes::RecipeKind::W3id,
        Some(k) => recipes::RecipeKind::parse(k).ok_or_else(|| {
            err_code(
                StatusCode::BAD_REQUEST,
                "bad-recipe-kind",
                format!("unknown recipe kind '{k}': expected w3id, htaccess or purl"),
            )
        })?,
    };
    let wants_json = match params.get("format") {
        Some("json") => true,
        Some("text") | Some("plain") => false,
        Some(other) => {
            return Err(err_code(
                StatusCode::BAD_REQUEST,
                "unknown-format",
                format!("unknown format '{other}': expected text or json"),
            ));
        }
        None => {
            let accept = combined_accept(&headers);
            let accept_str = accept.as_deref().unwrap_or("text/plain");
            matches!(
                crate::http::negotiate(accept_str, &["text/plain", "application/json"]),
                Some(1)
            )
        }
    };
    let base = params
        .get("base")
        .map(str::to_string)
        .unwrap_or_else(|| default_base_url(&st, &headers));
    let base = recipes::validate_base_url(&base)
        .map_err(|m| err_code(StatusCode::BAD_REQUEST, "bad-base-url", m))?;
    let mount = match params.get("mount") {
        Some(m) => Some(
            recipes::validate_mount(m)
                .map_err(|e| err_code(StatusCode::BAD_REQUEST, "bad-mount", e))?,
        ),
        None => None,
    };

    blocking(move || {
        let c = st.resources.read().map_err(ApiError::from)?;
        let r = crate::resources::find(&c, &id).ok_or_else(|| crate::resources::no_such(&id))?;
        if r.input.kind != crate::resources::Kind::Vocabulary {
            return Err(err_code(
                StatusCode::CONFLICT,
                "not-a-vocabulary",
                format!(
                    "{id} is a {}; only a vocabulary has hosted namespaces for recipes",
                    r.input.kind.as_str()
                ),
            ));
        }
        let export = recipes::generate(r, kind, &base, mount.as_deref())
            .map_err(|m| err_code(StatusCode::BAD_REQUEST, "bad-recipe", m))?;
        let mut resp = if wants_json {
            Json(export).into_response()
        } else {
            (
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                export.content,
            )
                .into_response()
        };
        resp.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept"));
        Ok(resp)
    })
    .await
}

/// Catalog and ontology documents and their errors depend on the current caller's
/// effective query grants and live data. Keep them out of HTTP caches.
async fn publication_read(
    st: Arc<AppState>,
    principal: Principal,
    f: impl FnOnce(&mut publication::Read<'_>) -> ApiResult + Send + 'static,
) -> Response {
    let grant = crate::server_memory::current_grant();
    let (cancel, _cancel_on_drop) = crate::http::cancel_on_drop();
    let mut response =
        blocking(move || f(&mut publication::Read::new(&st, &principal, grant, cancel)))
            .await
            .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub(super) fn json_response(
    read: &publication::Read<'_>,
    catalog: &crate::resources::CatalogFile,
    document: &impl serde::Serialize,
) -> ApiResult {
    read.check()?;
    let warning = read.discovery_license(catalog)?;
    let mut charge = read.output_charge()?;
    let mut output = ChargedLimitedWriter::new(read.st.limits.max_result_bytes, &mut charge);
    let result = serde_json::to_writer(&mut output, document);
    let buf = output.into_result()?;
    result.map_err(|e| ApiError::from(sparkles::Error::Io(std::io::Error::other(e))))?;
    read.check()?;
    Ok(warning.response(publication_body("application/json", buf, charge)))
}

fn publication_body(content_type: &'static str, buf: Vec<u8>, charge: MemoryCharge) -> Response {
    let bytes = Bytes::from_owner(ChargedBytes {
        buf,
        _charge: charge,
    });
    ([(header::CONTENT_TYPE, content_type)], Body::from(bytes)).into_response()
}

async fn catalog_search(
    State(st): St,
    Extension(principal): Extension<Principal>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let params = Params::from_query(&uri);
        let request = search::Request::native(&params)?;
        let catalog = read.catalog()?;
        search::response(read, &catalog, &request)
    })
    .await
}

async fn resource_document(
    State(st): St,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let params = Params::from_query(&uri);
        let (focus, download) = doc_options(&params)?;
        let catalog = read.catalog()?;
        let resource = crate::resources::find(&catalog, &id).ok_or_else(not_found)?;
        let terms = read.resource_terms(resource)?;
        if !terms.visible {
            return Err(not_found());
        }
        if focus.is_some_and(|iri| !terms.entries.contains_key(iri)) {
            return Err(not_found());
        }
        let warning = read.documentation_license(Some(&catalog), Some(resource), focus, &terms)?;
        Ok(warning.response(documentation(
            read,
            &resource.input.title,
            &terms,
            focus,
            download,
        )?))
    })
    .await
}

async fn ontology_document(
    State(st): St,
    Extension(principal): Extension<Principal>,
    Path(name): Path<String>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let params = Params::from_query(&uri);
        let (focus, download) = doc_options(&params)?;
        let terms = read.dataset_terms(&name)?;
        if focus.is_some_and(|iri| !terms.entries.contains_key(iri)) {
            return Err(not_found());
        }
        let catalog = super::export::read(&read.st.resources);
        let warning = read.documentation_license(catalog.as_deref(), None, focus, &terms)?;
        let title = terms
            .ontology_iri
            .as_deref()
            .and_then(|iri| terms.entries.get(iri).map(|term| term.label(iri, None)))
            .unwrap_or(&name);
        Ok(warning.response(documentation(read, title, &terms, focus, download)?))
    })
    .await
}

fn doc_options(params: &Params) -> ApiResult<(Option<&str>, bool)> {
    let focus = params.get("iri");
    if focus.is_some_and(|iri| !valid_lookup_iri(iri)) {
        return Err(bad("iri must be a valid absolute IRI"));
    }
    let download = match params.get("download") {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err(bad("download must be true or false")),
    };
    Ok((focus, download))
}

fn documentation(
    read: &publication::Read<'_>,
    title: &str,
    terms: &publication::Terms,
    focus: Option<&str>,
    download: bool,
) -> ApiResult {
    let mut charge = read.output_charge()?;
    let mut output = html::HtmlWriter::new(read.st.limits.max_result_bytes, &mut charge);
    docs::render(&mut output, &read.control, title, terms, focus, download)?;
    let mut response = publication_body(
        "text/html; charset=utf-8",
        output.into_string().into_bytes(),
        charge,
    );
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(html::HTML_CSP),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if download {
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename=\"ontology.html\""),
        );
    }
    Ok(response)
}

async fn ols_root() -> Response {
    (
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(serde_json::json!({"_links": {
            "ontologies": {"href": "/ols4/api/ontologies"},
            "search": {"href": "/ols4/api/search{?q}", "templated": true},
            "suggest": {"href": "/ols4/api/suggest{?q}", "templated": true},
        }})),
    )
        .into_response()
}

async fn ols_search(
    State(st): St,
    Extension(principal): Extension<Principal>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let catalog = read.catalog()?;
        ols::search_response(read, &catalog, &Params::from_query(&uri), false)
    })
    .await
}

async fn ols_suggest(
    State(st): St,
    Extension(principal): Extension<Principal>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let catalog = read.catalog()?;
        ols::search_response(read, &catalog, &Params::from_query(&uri), true)
    })
    .await
}

async fn ols_ontologies(
    State(st): St,
    Extension(principal): Extension<Principal>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let catalog = read.catalog()?;
        ols::ontology_list(read, &catalog, &Params::from_query(&uri))
    })
    .await
}

async fn ols_ontology(
    State(st): St,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let catalog = read.catalog()?;
        ols::ontology_response(read, &catalog, &id, &Params::from_query(&uri))
    })
    .await
}

async fn ols_term_list(
    State(st): St,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let catalog = read.catalog()?;
        ols::term_list(read, &catalog, &id, &Params::from_query(&uri))
    })
    .await
}

async fn ols_term(
    State(st): St,
    Extension(principal): Extension<Principal>,
    Path((id, iri)): Path<(String, String)>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let iri = ols::decode_iri(&iri)?;
        let catalog = read.catalog()?;
        ols::term_response(read, &catalog, &id, &iri, &Params::from_query(&uri))
    })
    .await
}

async fn ols_related(
    State(st): St,
    Extension(principal): Extension<Principal>,
    Path((id, iri, relation)): Path<(String, String, String)>,
    uri: Uri,
) -> Response {
    publication_read(st, principal, move |read| {
        let iri = ols::decode_iri(&iri)?;
        let relation = ols::Relation::parse(&relation)?;
        let catalog = read.catalog()?;
        ols::related_terms(
            read,
            &catalog,
            &id,
            &iri,
            relation,
            &Params::from_query(&uri),
        )
    })
    .await
}
