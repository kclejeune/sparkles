//! Source manager routes. Shared operations live in recipe, load, harvest and mint.

use super::grants::{Grants, View};
use super::harvest::registry;
use super::{Kind, Pin, load, mint, recipe, task};
use crate::auth::{Endpoint, Level, Principal};
use crate::http::params::WriteDeadline;
use crate::http::{ApiResult, Params, blocking, err_code};
use crate::state::{AppState, Dataset};
use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::de::DeserializeOwned;
use serde_json::json;
use sparkles::guard::WriteOptions;
use std::sync::Arc;

type St = State<Arc<AppState>>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/server/catalog/grants",
            get(read_grants).put(write_grants),
        )
        .route("/api/v1/server/catalog/sources", get(sources))
        .route(
            "/api/v1/server/catalog/sources/storage",
            get(super::usage::storage),
        )
        .route("/api/v1/server/catalog/sources/plan", post(plan))
        .route("/api/v1/server/catalog/sources/harvest", post(harvest))
        .route("/api/v1/server/catalog/sources/probe", post(probe_sizes))
        .route("/api/v1/server/catalog/registries", get(registries))
        .route("/api/v1/datasets/{ds}/catalog/load", post(execute))
        .route(
            "/api/v1/datasets/{ds}/catalog/manifests/{commit}",
            get(manifest),
        )
        .route(
            "/api/v1/datasets/{ds}/catalog/manifests/{commit}/reload",
            post(reload),
        )
        .route(
            "/api/v1/server/catalog/resources/{id}/versions/{version}/recipe",
            get(get_recipe),
        )
        .route(
            "/api/v1/server/catalog/resources/{id}/versions/{version}/lock",
            get(lock).post(check_lock),
        )
        .route(
            "/api/v1/datasets/{ds}/catalog/resources/{id}/versions/{version}/bundle",
            post(bundle),
        )
        .route(
            "/api/v1/datasets/{ds}/catalog/resources/{id}/versions/{version}/lock/propose",
            post(propose_lock),
        )
        .route(
            "/api/v1/datasets/{ds}/catalog/resources/{id}/mint",
            post(mint_iri),
        )
}

pub async fn no_store(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let private = path == "/mcp"
        || path.strip_prefix("/api/v1/datasets/").is_some_and(|rest| {
            rest.split_once('/')
                .is_some_and(|(_, path)| path.starts_with("catalog/"))
        })
        || [
            "/api/v1/server/catalog/sources",
            "/api/v1/server/catalog/resources",
            "/api/v1/server/catalog/grants",
            "/api/v1/server/catalog/registries",
        ]
        .into_iter()
        .any(|root| {
            path.strip_prefix(root)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
        });
    let mut response = next.run(req).await;
    if private {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

pub(super) fn parse<T: DeserializeOwned>(body: &[u8]) -> ApiResult<T> {
    serde_json::from_slice(body).map_err(|e| {
        err_code(
            StatusCode::BAD_REQUEST,
            "bad-resource-document",
            e.to_string(),
        )
    })
}

/// What `p` may do with each resource, decided once for a request.
pub fn view(st: &AppState, p: &Principal) -> View {
    st.resources.grants.view(p)
}

pub fn require_manifest_reader(p: &Principal, ds: &Dataset) -> ApiResult<()> {
    if ds.branch.is_some() {
        return Err(super::invalid("source manifests belong to the main branch").into());
    }
    if !p.can_at(&ds.name, Endpoint::Query, Level::Read)
        || p.view(&ds.name, Endpoint::Query)
            .is_some_and(|v| !v.reads_everything())
    {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "forbidden",
            "manifest reads need Query access to the whole dataset",
        ));
    }
    Ok(())
}

/// The sources that the caller sees. A caller without a catalog grant gets the answer of
/// a server without a catalog, which a client reads as the capability it lacks.
pub fn source_list(st: &AppState, view: &View) -> ApiResult<serde_json::Value> {
    sources_with_names(st, view, false)
}

/// The plan of a recipe among the resources that the caller sees.
pub fn load_plan(st: &AppState, view: &View, recipe: &recipe::Recipe) -> ApiResult<recipe::Plan> {
    view.entered()?;
    let catalog = view.catalog(st.resources.read()?);
    plan_install(&catalog, recipe)
}

/// Validate a new install against a visible catalog, including all dependencies.
pub fn plan_install(
    catalog: &super::CatalogFile,
    recipe: &recipe::Recipe,
) -> ApiResult<recipe::Plan> {
    let plan = recipe::plan(catalog, recipe)?;
    load::not_retired(catalog, &plan)?;
    Ok(plan)
}

/// Metadata previews prepare registrations, so they need a grant that can register.
pub fn harvest_preview(
    view: &View,
    request: super::harvest::Request,
) -> ApiResult<super::harvest::Preview> {
    view.enters_writing()?;
    Ok(super::harvest::preview(request)?)
}

/// The catalog for reading a pinned version with everything that it references.
fn closure(st: &AppState, view: &View, pin: &Pin) -> ApiResult<super::CatalogFile> {
    view.reads(&pin.resource)?;
    let catalog = st.resources.read()?;
    view.closed(&catalog, pin)?;
    Ok(catalog)
}

pub fn import_lock(st: &AppState, view: &View, pin: &Pin) -> ApiResult<recipe::ImportLock> {
    Ok(recipe::lock(&closure(st, view, pin)?, pin)?)
}

/// The recipe that installs a vocabulary with its imports.
pub fn bundle_recipe(st: &AppState, view: &View, pin: &Pin) -> ApiResult<recipe::Recipe> {
    view.changes(&pin.resource)?;
    Ok(recipe::bundle(&closure(st, view, pin)?, pin)?)
}

async fn sources(State(st): St, Extension(p): Extension<Principal>, uri: Uri) -> ApiResult {
    let names = Params::from_query(&uri).get("registries") == Some("true");
    blocking(move || Ok(Json(sources_with_names(&st, &view(&st, &p), names)?).into_response()))
        .await
}

fn sources_with_names(st: &AppState, view: &View, names: bool) -> ApiResult<serde_json::Value> {
    view.entered()?;
    let mut catalog = st.resources.read()?;
    catalog.resources.retain(|r| r.input.kind == Kind::Source);
    let mut list = super::http::listing(st, view, catalog);
    if names {
        let enabled = registry::effective(st)
            .into_iter()
            .filter(|(_, r)| r.is_enabled());
        list["registries"] = enabled.map(|(name, _)| name).collect();
    }
    Ok(list)
}

/// The registries that the server can browse, and the disabled ones. Only an administrator
/// sees their addresses.
pub fn registry_list(st: &AppState, view: &View) -> ApiResult<serde_json::Value> {
    view.entered()?;
    let all: Vec<_> = registry::effective(st)
        .iter()
        .map(|(name, r)| registry::describe(name, r, view.is_admin()))
        .collect();
    Ok(json!({
        "registries": all,
        "offline": st.outbound.switches.offline(),
    }))
}

/// `GET /api/v1/server/catalog/registries`
async fn registries(State(st): St, Extension(p): Extension<Principal>) -> ApiResult {
    let view = view(&st, &p);
    Ok(Json(registry_list(&st, &view)?).into_response())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    urls: Vec<String>,
}

/// `POST /api/v1/server/catalog/sources/probe`: the sizes of files that a caller is about
/// to register, as their origins state them.
async fn probe_sizes(State(st): St, Extension(p): Extension<Principal>, body: Bytes) -> ApiResult {
    view(&st, &p).enters_writing()?;
    let request: Probe = parse(&body)?;
    if !(1..=load::MAX_PROBES).contains(&request.urls.len()) {
        return Err(super::invalid(format!("name 1 to {} URLs", load::MAX_PROBES)).into());
    }
    blocking(move || {
        let files = load::sizes(&st, request.urls, &WriteOptions::default())?;
        Ok(Json(json!({ "files": files })).into_response())
    })
    .await
}

/// `POST /api/v1/server/catalog/resources/{id}/versions/{version}/pin`: read the files of a
/// version that have no digest, and record their digests and sizes.
pub(super) async fn pin_version(
    State(st): St,
    Path((resource, version)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let pin = Pin { resource, version };
    let wanted = pin.clone();
    task::respond(
        st,
        p,
        task::PIN,
        (pin.resource.clone(), String::new()),
        &uri,
        &headers,
        move |st, p| load::unpinned(st, &view(st, p), &pin, &WriteOptions::default()).map(|_| ()),
        move |st, p, opts, progress| {
            let files = load::fetch_and_pin(st, p, &wanted, opts, progress)?;
            super::http::audit("resource_version_pin", &wanted.resource, &p.id());
            Ok(json!({"resource": wanted.resource, "version": wanted.version, "files": files}))
        },
    )
    .await
}

async fn plan(State(st): St, Extension(p): Extension<Principal>, body: Bytes) -> ApiResult {
    let view = view(&st, &p);
    view.entered()?;
    let recipe = recipe::decode(&body)?;
    blocking(move || Ok(Json(load_plan(&st, &view, &recipe)?).into_response())).await
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Harvest {
    pub registry: Option<String>,
    pub kind: Option<super::harvest::Kind>,
    pub document: Option<String>,
    pub query: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

impl Harvest {
    pub fn preview(self, st: &AppState, view: &View) -> ApiResult<super::harvest::Preview> {
        use super::harvest::{Adapter, Request, adapters};
        view.enters_writing()?;
        let request = match (self.registry, self.kind, self.document) {
            (None, Some(kind), Some(document)) => Request { kind, document },
            (Some(name), None, None) => {
                let (_, registry) = registry::effective(st)
                    .into_iter()
                    .find(|(n, _)| *n == name)
                    .ok_or_else(|| super::invalid("unknown registry"))?;
                if !registry.is_enabled() {
                    return Err(err_code(
                        StatusCode::CONFLICT,
                        "registry-disabled",
                        format!("the registry {name} is disabled on this server"),
                    ));
                }
                let opts = WriteOptions::default();
                let reader = load::RegistryReader::new(
                    st,
                    registry.endpoint.as_deref().unwrap_or_default(),
                    registry.kind == Some(Adapter::Ontoportal),
                    load::PAGE_BYTES,
                    &opts,
                );
                let window = adapters::Window {
                    query: self.query.as_deref().unwrap_or_default(),
                    offset: self.offset.unwrap_or_default(),
                    limit: self.limit,
                };
                return adapters::browse(&registry, window, &reader);
            }
            _ => return Err(super::invalid("supply either registry or kind and document").into()),
        };
        let mut preview = harvest_preview(view, request)?;
        preview.filter(
            self.query.as_deref().unwrap_or_default(),
            self.offset.unwrap_or_default(),
            self.limit,
        );
        Ok(preview)
    }
}

async fn harvest(State(st): St, Extension(p): Extension<Principal>, body: Bytes) -> ApiResult {
    let view = view(&st, &p);
    view.enters_writing()?;
    let request: Harvest = parse(&body)?;
    blocking(move || Ok(Json(request.preview(&st, &view)?).into_response())).await
}

async fn get_recipe(
    State(st): St,
    Path((resource, version)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    blocking(move || {
        let pin = Pin { resource, version };
        let catalog = closure(&st, &view(&st, &p), &pin)?;
        Ok(Json(recipe::from_version(&catalog, &pin)?).into_response())
    })
    .await
}

async fn lock(
    State(st): St,
    Path((resource, version)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    blocking(move || {
        let pin = Pin { resource, version };
        Ok(Json(import_lock(&st, &view(&st, &p), &pin)?).into_response())
    })
    .await
}

fn grants_response(grants: &Grants) -> Response {
    let mut response = Json(grants).into_response();
    if let Ok(tag) = HeaderValue::from_str(&grants.etag()) {
        response.headers_mut().insert(header::ETAG, tag);
    }
    response
}

/// The file's own reason stays in the log, as for the catalog.
fn grants_error(e: super::Error) -> crate::http::ApiError {
    match e {
        super::Error::Unreadable(reason) => {
            sparkles::error::report_internal(format_args!("source grants: {reason}"));
            err_code(
                StatusCode::SERVICE_UNAVAILABLE,
                "source-grants-unreadable",
                "the source grants cannot be read, so only server administrators see the catalog; replace them to repair the file",
            )
        }
        e => e.into(),
    }
}

/// `GET /api/v1/server/catalog/grants`
async fn read_grants(State(st): St) -> ApiResult {
    st.resources
        .grants
        .read()
        .map(|g| grants_response(&g))
        .map_err(grants_error)
}

/// `PUT /api/v1/server/catalog/grants`: replace every grant. The change advances the access
/// generation, so a load or a task that was authorized before it cannot publish.
async fn write_grants(
    State(st): St,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    super::http::writable(&st)?;
    let grants: Grants = parse(&body)?;
    let tags = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    blocking(move || {
        #[cfg(feature = "auth")]
        let _update = st
            .auth
            .as_ref()
            .map(|auth| auth.authority_registry().begin_update());
        let grants = st
            .resources
            .grants
            .replace(grants, tags.as_deref())
            .map_err(grants_error)?;
        tracing::info!(
            target: "sparkles::audit",
            event = "source_grants_replace",
            grants = grants.grants.len(),
            principal = p.id().as_str()
        );
        Ok(grants_response(&grants))
    })
    .await
}

async fn check_lock(
    State(st): St,
    Path((resource, version)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    body: Bytes,
) -> ApiResult {
    let view = view(&st, &p);
    view.reads(&resource)?;
    let given: recipe::ImportLock = recipe::decode(&body)?;
    blocking(move || {
        let pin = Pin { resource, version };
        let expected = import_lock(&st, &view, &pin)?;
        if given != expected {
            return Err(err_code(
                StatusCode::CONFLICT,
                "import-lock-mismatch",
                "the import lock differs from the catalog's pinned versions",
            ));
        }
        Ok(Json(expected).into_response())
    })
    .await
}

type Cancel = crate::obs::CancelOnDrop;

/// The options of a write request, whose clock has not started.
fn deadline(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    headers: &HeaderMap,
    uri: &Uri,
) -> ApiResult<(WriteDeadline, Cancel)> {
    super::http::writable(st)?;
    let params = Params::from_query(uri);
    let (mut deadline, cancel) = crate::http::body_write_options(st, &params, headers, Some(p))?;
    deadline.opts.precondition =
        crate::http::dataset_write_precondition(headers, ds.store.dataset_id());
    Ok((deadline, cancel))
}

fn options(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    headers: &HeaderMap,
    uri: &Uri,
) -> ApiResult<(WriteOptions, Cancel)> {
    let (deadline, cancel) = deadline(st, ds, p, headers, uri)?;
    Ok((deadline.start().0, cancel))
}

/// The recipe of a load, and the manifest that it repeats.
type Wanted = (recipe::Recipe, Option<(u64, recipe::Plan)>);

/// Load the recipe that `wanted` finds, in the request or as a task with `async=true`.
async fn load_into(
    st: Arc<AppState>,
    name: &str,
    p: Principal,
    uri: &Uri,
    headers: &HeaderMap,
    wanted: impl FnOnce(&AppState, &Dataset) -> ApiResult<Wanted> + Send + 'static,
) -> ApiResult {
    let ds = crate::http::dataset(&st, name)?;
    let (deadline, cancel) = deadline(&st, &ds, &p, headers, uri)?;
    if !task::asked(&Params::from_query(uri))? {
        let _cancel = cancel;
        let (opts, _) = deadline.start();
        return blocking(move || {
            let (recipe, previous) = wanted(&st, &ds)?;
            Ok(Json(load::execute(&st, &ds, &p, recipe, previous, opts)?).into_response())
        })
        .await;
    }
    blocking(move || {
        let (recipe, previous) = wanted(&st, &ds)?;
        let old = previous.as_ref().map(|(_, plan)| plan);
        let ids = load::admit(&st, &ds, &p, &recipe, old)?;
        let (state, name, principal) = (st.clone(), ds.name.clone(), p.clone());
        let task = task::start(&st, &principal, task::LOAD, &name, ids, move |progress| {
            let opts = progress.options(deadline);
            load::execute_with(&state, &ds, &p, recipe, previous, opts, progress, None)
        })?;
        Ok(crate::http::tasks_ctx::accepted(task))
    })
    .await
}

async fn execute(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    crate::http::dataset(&st, &name)?;
    super::http::writable(&st)?;
    let recipe = recipe::decode(&body)?;
    load_into(st, &name, p, &uri, &headers, move |_, _| Ok((recipe, None))).await
}

async fn manifest(
    State(st): St,
    Path((name, seq)): Path<(String, u64)>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let ds = crate::http::dataset(&st, &name)?;
    require_manifest_reader(&p, &ds)?;
    blocking(move || {
        let manifest = load::read(&st, &ds, seq)?;
        Ok(Json(manifest.shown(&view(&st, &p))).into_response())
    })
    .await
}

async fn reload(
    State(st): St,
    Path((name, seq)): Path<(String, u64)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = crate::http::dataset(&st, &name)?;
    require_manifest_reader(&p, &ds)?;
    load_into(st, &name, p, &uri, &headers, move |st, ds| {
        let old = load::read(st, ds, seq)?;
        Ok((old.recipe, Some((seq, old.plan))))
    })
    .await
}

async fn bundle(
    State(st): St,
    Path((name, resource, version)): Path<(String, String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let view = view(&st, &p);
    view.changes(&resource)?;
    load_into(st, &name, p, &uri, &headers, move |st, _| {
        let pin = Pin { resource, version };
        Ok((bundle_recipe(st, &view, &pin)?, None))
    })
    .await
}

async fn mint_iri(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    let ds = crate::http::dataset(&st, &name)?;
    let (opts, _cancel) = options(&st, &ds, &p, &headers, &uri)?;
    let request = parse(&body)?;
    blocking(move || Ok(Json(mint::reserve(&st, &ds, &p, &id, request, opts)?).into_response()))
        .await
}

/// Persist just the review artifact. A proposal neither changes the catalog's
/// current version nor loads any of the proposed distributions.
async fn propose_lock(
    State(st): St,
    Path((name, resource, version)): Path<(String, String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    let view = view(&st, &p);
    view.reads(&resource)?;
    let ds = crate::http::dataset(&st, &name)?;
    let (mut opts, _cancel) = options(&st, &ds, &p, &headers, &uri)?;
    if ds.branch.is_none() {
        return Err(super::invalid("lock proposals need a non-main review branch").into());
    }
    let given: recipe::ImportLock = recipe::decode(&body)?;
    blocking(move || {
        use oxrdf::{Literal, NamedNode, Quad};
        use sparkles::commit::CommitKind;
        opts.check()?;
        let graph = format!("urn:sparkles-vocabulary-locks:{resource}");
        opts.graphs = p.view(&ds.name, Endpoint::Update);
        if !p.can_at(&ds.name, Endpoint::Update, Level::Write)
            || opts
                .graphs
                .as_ref()
                .is_some_and(|v| v.triples.is_some() || !v.writable_iri(&graph))
        {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "forbidden",
                "lock proposals need Update access to the proposal graph",
            ));
        }
        let target = Pin { resource, version };
        let proposal = lock_proposal(&st, &view, given, target)?;
        opts.check()?;
        let id = format!("urn:uuid:{}", uuid::Uuid::new_v4());
        let quad = Quad::new(
            NamedNode::new_unchecked(id.clone()),
            NamedNode::new_unchecked("urn:sparkles:vocabularyLockProposal"),
            Literal::new_typed_literal(
                proposal.to_string(),
                NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON"),
            ),
            NamedNode::new_unchecked(graph.clone()),
        );
        opts.before_publish = Some(sparkles::guard::PublishHook::new(move || {
            if st.access_current(&p) {
                Ok(())
            } else {
                Err(sparkles::Error::NotPermitted(
                    "the caller's authorization changed during the proposal".into(),
                ))
            }
        }));
        let mut txn = ds.store.try_write_with(CommitKind::Transaction, opts)?;
        let keys = txn.encode_quad(&quad, &mut Default::default())?;
        txn.insert(keys)?;
        let receipt = txn.commit()?;
        Ok(Json(json!({
            "branch": ds.branch_name(), "graph": graph, "id": id,
            "proposal": proposal, "receipt": receipt
        }))
        .into_response())
    })
    .await
}

fn lock_proposal(
    st: &AppState,
    view: &View,
    given: recipe::ImportLock,
    target: Pin,
) -> ApiResult<serde_json::Value> {
    let base = &given.root.pin;
    let catalog = closure(st, view, &target)?;
    if base.resource == target.resource {
        view.closed(&catalog, base)?;
    }
    if base.resource != target.resource || recipe::lock(&catalog, base)? != given {
        return Err(err_code(
            StatusCode::CONFLICT,
            "import-lock-mismatch",
            "the baseline lock differs from the catalog",
        ));
    }
    if base == &target {
        return Err(super::invalid("the proposed version must differ from the baseline").into());
    }
    // Both closures must consist entirely of vocabularies. The lock
    // verifier also rejects conflicting pins through a diamond.
    recipe::bundle(&catalog, base)?;
    recipe::bundle(&catalog, &target)?;
    let proposed = recipe::lock(&catalog, &target)?;
    let removed = given.difference(&proposed);
    let added = proposed.difference(&given);
    let report = super::report::license_report(
        &catalog,
        &target.resource,
        Some(&target.version),
        st.license_policy,
    )?;
    Ok(json!({
        "format": 1, "kind": "vocabulary-lock-proposal",
        "base": given, "proposed": proposed, "added": added, "removed": removed,
        "gates": {"lockVerified": true, "termsAccepted": report.unaccepted.is_empty(), "redistribution": report.verdict}
    }))
}

/// Run a pinned fetch or recipe on a stopped catalog, using the same task
/// progress, license checks and commit path as the server.
pub enum LocalOperation {
    Fetch(Pin),
    Load {
        dataset: String,
        recipe: recipe::Recipe,
    },
}

impl LocalOperation {
    pub fn start(self, st: &Arc<AppState>) -> ApiResult<crate::state::Task> {
        let p = Principal::local();
        let state = st.clone();
        super::http::writable(st)?;
        match self {
            Self::Fetch(pin) => {
                load::fetchable(st, &view(st, &p), &pin, &WriteOptions::default())?;
                task::start(
                    st,
                    &p,
                    task::FETCH,
                    "",
                    [pin.resource.clone()],
                    move |progress| {
                        let files = load::fetch(
                            &state,
                            &Principal::local(),
                            &pin,
                            &WriteOptions::default(),
                            progress,
                        )?;
                        Ok(json!({"resource":pin.resource,"version":pin.version,"files":files}))
                    },
                )
            }
            Self::Load { dataset, recipe } => {
                let ds = crate::http::dataset(st, &dataset)?;
                let ids = load::admit(st, &ds, &p, &recipe, None)?;
                task::start(st, &p, task::LOAD, &dataset, ids, move |progress| {
                    load::execute_with(
                        &state,
                        &ds,
                        &Principal::local(),
                        recipe,
                        None,
                        WriteOptions::default(),
                        progress,
                        None,
                    )
                })
            }
        }
    }
}
