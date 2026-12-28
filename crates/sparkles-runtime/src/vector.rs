//! Vector indexes in the server: `/api/v1/datasets/{ds}/indexes/vector` (status) and
//! `/api/v1/datasets/{ds}/indexes/vector/{name}` (create, replace, drop, rebuild, recall, reembed) and the
//! embedding workers of indexes that compute their vectors.
//!
//! Authorization (the route table in `auth/routes.rs`): the `GET`s and `POST …/recall`
//! need `read` on `{ds}`; `PUT`, `DELETE`, `POST …/rebuild` and `POST …/reembed` need
//! `admin`.
//!
//! Embedding requests leave the server only for an index whose configuration names an
//! endpoint, through the server's outbound policy. Configurations set through the API
//! name their API key by an operator-defined secret (`serve --embedding-secret`), never
//! by an environment variable or file of the server.

use crate::http::{AdminBody, ApiResult, blocking, dataset, err, err_code, task_start_check};
use crate::state::TaskFailure;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value as J, json};
use sparkles::id::Id;
use sparkles::store::AuxiliaryIndex;
use sparkles::vector::{VectorIndexRequest, VectorIndexStatus};
use std::sync::Arc;

type St = State<Arc<crate::state::AppState>>;

/// The task kind of vector index builds.
const TASK: &str = "vector-index";

pub fn routes() -> Router<Arc<crate::state::AppState>> {
    Router::new()
        .route("/api/v1/datasets/{ds}/indexes/vector", get(status))
        .route(
            "/api/v1/datasets/{ds}/indexes/vector/{name}",
            get(index_status).put(create).delete(drop_index),
        )
        .route(
            "/api/v1/datasets/{ds}/indexes/vector/{name}/rebuild",
            post(rebuild),
        )
        .route(
            "/api/v1/datasets/{ds}/indexes/vector/{name}/reembed",
            post(reembed),
        )
        .route(
            "/api/v1/datasets/{ds}/indexes/vector/{name}/recall",
            post(recall),
        )
        .route(
            "/api/v1/datasets/{ds}/indexes/vector/{name}/projection",
            get(crate::projection::answer).post(crate::projection::compute),
        )
        .route(
            "/api/v1/datasets/{ds}/indexes/vector-projections",
            get(crate::projection::list),
        )
}

/// `GET /api/v1/datasets/{ds}/indexes/vector`: the memory budget, the configured indexes, and the predicates
/// packed without a configuration in the current generation (on their first search).
async fn status(
    State(st): St,
    Path(name): Path<String>,
    axum::Extension(p): axum::Extension<crate::auth::Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    let snap = ds.store.snapshot();
    let vectors = &snap.generation.vectors;
    let predicates: Vec<J> = vectors
        .status()
        .into_iter()
        .map(|p| {
            let iri = match snap.term(Id(p.predicate)) {
                Some(oxrdf::Term::NamedNode(n)) => n.into_string(),
                other => other.map(|t| t.to_string()).unwrap_or_default(),
            };
            json!({
                "predicate": iri,
                "bytes": p.bytes,
                "malformed": p.malformed,
                "dimensions": p.dims.iter().map(|(dim, rows)| json!({ "dimension": dim, "vectors": rows })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut doc = json!({
        "budgetBytes": sparkles::vector::budget(),
        "usedBytes": vectors.used_bytes(),
        "generation": snap.generation.name,
        "indexes": ds
            .dataset
            .indexes()
            .vector()
            .list()
            .iter()
            .map(|i| with_local(&st, i))
            .collect::<Vec<_>>(),
        "predicates": predicates,
    });
    crate::obs::index_health(&mut doc, &ds, &p, Some(AuxiliaryIndex::Vector));
    Ok(Json(doc))
}

fn unknown(name: &str) -> crate::http::ApiError {
    err(StatusCode::NOT_FOUND, format!("no vector index {name}"))
}

/// An index's status, with `embedding.local` when its embedding names a local provider
/// of the model configuration: the model's state and memory (spec F12).
fn with_local(st: &crate::state::AppState, s: &VectorIndexStatus) -> J {
    let mut v = serde_json::to_value(s).unwrap_or_default();
    if let (Some(e), Some(l), Some(m)) = (&s.embedding, &st.local_models, st.models())
        && let Some(p) = &e.config.provider
        && let Some(j) = l.describe_one(&m.config, p, &e.config.model)
    {
        v["embedding"]["local"] = j;
    }
    v
}

/// `GET /api/v1/datasets/{ds}/indexes/vector/{name}`
async fn index_status(
    State(st): St,
    Path((ds_name, name)): Path<(String, String)>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    ds.store
        .snapshot()
        .check_index_config(AuxiliaryIndex::Vector)?;
    ds.dataset
        .indexes()
        .vector()
        .get(&name)
        .map(|i| Json(with_local(&st, &i)))
        .ok_or_else(|| unknown(&name))
}

/// `PUT /api/v1/datasets/{ds}/indexes/vector/{name}`: create (`201`) or replace (`200`) the index; the body
/// is its configuration. The build runs in a background task:
/// `{"index": VectorIndexStatus, "task": Task}`.
async fn create(
    State(st): St,
    Path((ds_name, name)): Path<(String, String)>,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(crate::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &ds_name)?;
    ds.store
        .snapshot()
        .check_index_config(AuxiliaryIndex::Vector)?;
    let request: VectorIndexRequest = serde_json::from_slice(&body).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid vector index configuration: {e}. Send one index definition from vector.json indexes, with its name in the URL"),
        )
    })?;
    let dimension = match request.dimension {
        Some(d) => d,
        None => {
            let (st, ds, request) = (st.clone(), ds.clone(), request.clone());
            blocking(move || infer_dimension(&st, &ds, &request)).await?
        }
    };
    let cfg = request.into_config(dimension);
    cfg.validate().map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid vector index configuration: {e}"),
        )
    })?;
    if let Some(e) = &cfg.embedding {
        check_embedding(&sparkles::vector::embed::environment(), e).map_err(|m| {
            err(
                StatusCode::BAD_REQUEST,
                format!("invalid vector index configuration: embedding.{m}"),
            )
        })?;
    }
    task_start_check(&st, None, &ds_name)?;
    let created = {
        let ds = ds.clone();
        let name = name.clone();
        blocking(move || Ok(ds.dataset.indexes().vector().put(&name, cfg)?)).await?
    };
    let index = ds
        .dataset
        .indexes()
        .vector()
        .get(&name)
        .ok_or_else(|| unknown(&name))?;
    ensure_worker(&st, &ds);
    let task = start_wait(&st, &ds_name, ds, name, "building the vector index");
    let code = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((code, Json(json!({ "index": index, "task": task }))).into_response())
}

/// The `dimension` of a configuration that gives none: the dimension of the local
/// embedding model it names when the model is loaded, else that of the vectors its
/// predicate already holds. The two must agree when both are known.
fn infer_dimension(
    st: &crate::state::AppState,
    ds: &crate::state::Dataset,
    cfg: &VectorIndexRequest,
) -> ApiResult<usize> {
    let bad = |m: String| {
        err_code(
            StatusCode::BAD_REQUEST,
            "vector-dimension",
            format!("invalid vector index configuration: {m}"),
        )
    };
    let embedding = cfg.embedding.as_ref();
    let model = match (
        embedding.and_then(|e| e.provider.as_deref()),
        embedding.map(|e| e.model.as_str()),
        &st.local_models,
        st.models(),
    ) {
        (Some(p), Some(model), Some(l), Some(m)) => l
            .describe_one(&m.config, p, model)
            .and_then(|j| j["dimension"].as_u64())
            .map(|d| d as usize),
        _ => None,
    };
    let data = ds.dataset.indexes().vector().dimension_of(&cfg.predicate)?;
    match (model, data) {
        (Some(m), Some(d)) if m != d => Err(bad(format!(
            "dimension: the embedding model makes {m}-dimensional vectors, but the predicate \
             already holds {d}-dimensional ones; give the dimension"
        ))),
        (Some(d), _) | (None, Some(d)) => Ok(d),
        (None, None) => Err(bad(
            "dimension: missing, and it cannot be inferred: the predicate holds no vectors \
             yet and no loaded local embedding model is named; give the dimension"
                .into(),
        )),
    }
}

/// A task that follows the build of index `name` until it is over.
fn start_wait(
    st: &Arc<crate::state::AppState>,
    ds_name: &str,
    ds: Arc<crate::state::Dataset>,
    name: String,
    what: &'static str,
) -> crate::state::Task {
    let scope = crate::state::BranchScope::of(&ds);
    st.start_task_on(
        st.next_task_id(),
        TASK,
        ds_name,
        scope,
        None,
        false,
        move |h| {
            h.progress(0.0, what);
            let indexes = ds.dataset.indexes().vector();
            let (sampled, of) = (indexes.clone(), name.clone());
            let s = sparkles::progress::observed(
                || indexes.wait(&name),
                move || sampled.build_progress(&of),
                |p| h.measured(p, 0.0..1.0, what),
            )
            .ok_or_else(|| TaskFailure::error(format!("vector index {name} was dropped")))?;
            if s.state == "over-budget" {
                let why = s.message.unwrap_or_else(|| s.state.clone());
                return Err(TaskFailure::error(format!("vector index {name}: {why}")));
            }
            if s.state == "failed" {
                // the store logged the cause
                return Err(TaskFailure::error(format!(
                    "vector index {name} could not be built; GET /api/v1/datasets/{}/indexes/vector/{name} shows its state",
                    ds.name
                )));
            }
            Ok(format!("vector index {name}: {} rows, {}", s.rows, s.state))
        },
    )
}

/// `DELETE /api/v1/datasets/{ds}/indexes/vector/{name}`
async fn drop_index(State(st): St, Path((ds_name, name)): Path<(String, String)>) -> ApiResult {
    if st.read_only {
        return Err(crate::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &ds_name)?;
    blocking(move || {
        ds.dataset.indexes().vector().drop(&name)?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

/// `POST /api/v1/datasets/{ds}/indexes/vector/{name}/rebuild`: build the index again from RDF (`202` and a
/// task).
async fn rebuild(State(st): St, Path((ds_name, name)): Path<(String, String)>) -> ApiResult {
    if st.read_only {
        return Err(crate::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &ds_name)?;
    task_start_check(&st, None, &ds_name)?;
    ds.dataset.indexes().vector().rebuild(&name)?;
    let task = start_wait(&st, &ds_name, ds, name, "rebuilding the vector index");
    Ok(crate::http::tasks_ctx::accepted(task))
}

/// `POST /api/v1/datasets/{ds}/indexes/vector/{name}/reembed`: embed every selected text of the index again
/// (`202` and the index's status).
async fn reembed(State(st): St, Path((ds_name, name)): Path<(String, String)>) -> ApiResult {
    if st.read_only {
        return Err(crate::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &ds_name)?;
    ds.store
        .snapshot()
        .check_index_config(AuxiliaryIndex::Vector)?;
    let vectors = ds.dataset.indexes().vector();
    let index = vectors.get(&name).ok_or_else(|| unknown(&name))?;
    if index.embedding.is_none() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("vector index {name} has no embedding configuration"),
        ));
    }
    vectors.reembed(&name)?;
    ensure_worker(&st, &ds);
    let index = vectors.get(&name).ok_or_else(|| unknown(&name))?;
    Ok((StatusCode::ACCEPTED, Json(index)).into_response())
}

/// What the API accepts of an embedding configuration beyond its own validation: an
/// API key named by a secret the operator defined, and an endpoint the outbound policy
/// does not refuse outright (an address literal; names are checked when resolved).
pub fn check_embedding(
    env: &sparkles::vector::embed::Environment,
    e: &sparkles::vector::embed::EmbeddingConfig,
) -> std::result::Result<(), String> {
    use sparkles::vector::embed::ApiKey;
    match &e.api_key {
        Some(k) if k.is_local() => {
            return Err(
                "apiKey: the API accepts {\"secret\": NAME}, a secret defined with `serve --embedding-secret NAME=env:VAR|file:PATH`; environment variables and files are for the local command line"
                    .into(),
            );
        }
        Some(ApiKey::Secret(n)) if !env.secrets.contains_key(n) => {
            return Err(format!(
                "apiKey: no secret named {n:?} is defined (serve --embedding-secret {n}=env:VAR|file:PATH)"
            ));
        }
        _ => {}
    }
    // a provider is resolved when a batch runs, from the model configuration then
    if e.provider.is_some() {
        return Ok(());
    }
    env.outbound
        .check_url(&e.url)
        .map_err(|f| format!("url: {f}"))?;
    Ok(())
}

/// Start the embedding worker of `ds` if it has an index that embeds and none runs
/// (not on a read-only server, or with `--no-embedding`).
pub fn ensure_worker(st: &Arc<crate::state::AppState>, ds: &Arc<crate::state::Dataset>) {
    if st.read_only || !sparkles::vector::embed::environment().enabled {
        return;
    }
    let shared = ds.store.embedder();
    if !shared.active() || !shared.claim_spawn() {
        return;
    }
    let weak = Arc::downgrade(ds);
    let name = ds.name.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("embed-{name}"))
        .spawn(move || {
            tracing::info!(target: "sparkles::vector", "embedding worker of /{name} started");
            sparkles::vector::embed::run_worker(shared, &|f| match weak.upgrade() {
                Some(ds) => {
                    f(&ds.store);
                    true
                }
                None => false,
            });
            tracing::info!(target: "sparkles::vector", "embedding worker of /{name} stopped");
        });
    if let Err(e) = spawned {
        tracing::error!(target: "sparkles::vector", "cannot start an embedding worker: {e}");
    }
}

/// Every second, start the embedding workers that datasets need: those opened, restored
/// or configured since.
pub fn spawn_embedders(st: Arc<crate::state::AppState>) {
    if let Err(e) = crate::lifecycle::supervise(st, "embed-supervisor", |st| {
        for ds in st.datasets().values() {
            ensure_worker(st, ds);
        }
    }) {
        tracing::error!("cannot start embed-supervisor: {e}");
    }
}

/// The embedding series of the indexes that embed (`sparkles_embedding_*`), by dataset
/// label and index. Datasets past `--metrics-max-datasets` share `$other`: their counters
/// and backlogs add up, and their lag is the largest.
pub fn metrics(st: &crate::state::AppState, out: &mut String) {
    use sparkles::vector::embed::FailureKind;
    use std::collections::BTreeMap;
    use std::fmt::Write;
    let datasets: Vec<Arc<crate::state::Dataset>> = st.datasets().values().cloned().collect();
    let mut all: BTreeMap<(String, String), sparkles::vector::embed::EmbeddingMetrics> =
        BTreeMap::new();
    for d in &datasets {
        for m in d.store.embedding_metrics() {
            let key = (st.metrics.existing_dataset_label(&d.name), m.index.clone());
            let a = all.entry(key).or_default();
            a.requests += m.requests;
            a.inputs += m.inputs;
            a.vectors += m.vectors;
            for (x, y) in a.failures.iter_mut().zip(m.failures) {
                *x += y;
            }
            a.backlog += m.backlog;
            a.lag = a.lag.max(m.lag);
        }
    }
    if all.is_empty() {
        return;
    }
    let label = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    };
    let family = |o: &mut String, name: &str, kind: &str, help: &str| {
        let _ = writeln!(o, "# HELP {name} {help}");
        let _ = writeln!(o, "# TYPE {name} {kind}");
    };
    type Pick = fn(&sparkles::vector::embed::EmbeddingMetrics) -> u64;
    let simple: [(&str, &str, &str, Pick); 5] = [
        (
            "sparkles_embedding_requests_total",
            "counter",
            "Requests to the embeddings endpoint, retries included.",
            |m| m.requests,
        ),
        (
            "sparkles_embedding_inputs_total",
            "counter",
            "Inputs sent to the embeddings endpoint (cached inputs are not sent).",
            |m| m.inputs,
        ),
        (
            "sparkles_embedding_vectors_total",
            "counter",
            "Vectors the embedding worker wrote.",
            |m| m.vectors,
        ),
        (
            "sparkles_embedding_backlog",
            "gauge",
            "Subjects (per graph) waiting to be embedded.",
            |m| m.backlog,
        ),
        (
            "sparkles_embedding_lag_commits",
            "gauge",
            "Commits since the newest one whose text is all embedded.",
            |m| m.lag,
        ),
    ];
    for (name, kind, help, pick) in simple {
        family(out, name, kind, help);
        for ((ds, index), m) in &all {
            let _ = writeln!(
                out,
                "{name}{{dataset=\"{}\",index=\"{}\"}} {}",
                label(ds),
                label(index),
                pick(m)
            );
        }
    }
    family(
        out,
        "sparkles_embedding_failures_total",
        "counter",
        "Embedding failures by kind: failed batches (transient, auth, refused, fatal, write), inputs the provider refused or answered with an unusable vector (rejected), and pairs whose text could not be read (read).",
    );
    for ((ds, index), m) in &all {
        for (k, n) in FailureKind::ALL.iter().zip(m.failures) {
            let _ = writeln!(
                out,
                "sparkles_embedding_failures_total{{dataset=\"{}\",index=\"{}\",kind=\"{}\"}} {n}",
                label(ds),
                label(index),
                k.name()
            );
        }
    }
}

/// `POST /api/v1/datasets/{ds}/indexes/vector/{name}/recall?samples=100&k=10&ef=`: recall@k of the graph
/// against the exact search, with stored vectors as the queries.
async fn recall(
    State(st): St,
    Path((ds_name, name)): Path<(String, String)>,
    uri: Uri,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    let params: Vec<(String, String)> = uri
        .query()
        .map(|q| form_urlencoded::parse(q.as_bytes()).into_owned().collect())
        .unwrap_or_default();
    let num = |k: &str, d: usize, max: usize| -> ApiResult<usize> {
        match params.iter().find(|(a, _)| a == k) {
            None => Ok(d),
            Some((_, v)) => v
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=max).contains(n))
                .ok_or_else(|| err(StatusCode::BAD_REQUEST, format!("{k}: 1 to {max}"))),
        }
    };
    let samples = num("samples", 100, 10_000)?;
    let k = num("k", 10, sparkles::vector::MAX_K)?;
    let ef = match params.iter().any(|(a, _)| a == "ef") {
        true => Some(num("ef", 64, sparkles::vector::config::MAX_EF)?),
        false => None,
    };
    let opts = sparkles::handles::RecallOptions { samples, k, ef };
    let r = blocking(move || Ok(ds.dataset.indexes().vector().recall(&name, &opts)?)).await?;
    Ok(Json(serde_json::to_value(r).unwrap()))
}
