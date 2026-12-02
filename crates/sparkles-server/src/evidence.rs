//! Evidence-profile settings and source holds in the server (spec C25 §3 and §7):
//! `GET` and `PUT /$/evidence/{ds}/settings` read and record a dataset's evidence
//! settings, `POST /$/evidence/{ds}/detach` stops protecting one graph of their roles,
//! `POST /$/evidence/{ds}/projections/reconcile` rebuilds a review policy's accepted
//! projection after a changed protection, and `GET` and `POST /$/evidence/{ds}/holds`
//! and `DELETE /$/evidence/{ds}/holds/{id}` list, acquire and release durable source
//! holds.
//! `POST /{ds}/claims/resolve` verifies evidence references at their exact retained
//! views and records by their publication origin, and `POST /{ds}/claims` publishes
//! authenticated claim proposals (see [`claims`]).
//!
//! Authorization (the route table in `auth/routes.rs`): every `/$/evidence` route needs
//! `admin` on `{ds}`. The settings name the dataset's protected graphs and policies,
//! and holds name commits of any branch and decide what history is retained. The
//! resolution route needs `read` on `{ds}` through the query endpoint, and each stored
//! fact needs it on the dataset and branch the reference names, under their current
//! names. A reference the caller cannot read answers as a missing one does.

use crate::auth::Principal;
use crate::http::{AdminBody, ApiResult, blocking, dataset, err};
use crate::state::AppState;
use axum::Extension;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value as J, json};
use sparkles::evidence::SettingsStatus;
use sparkles::task::Control;
use std::sync::Arc;

type St = State<Arc<AppState>>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/$/evidence/{ds}/settings",
            get(get_settings).put(put_settings),
        )
        .route("/$/evidence/{ds}/detach", post(detach))
        .route(
            "/$/evidence/{ds}/identities/rebuild",
            post(review::rebuild_identities),
        )
        .route("/$/evidence/{ds}/reauthenticate", post(reauthenticate))
        .route(
            "/$/evidence/{ds}/projections/reconcile",
            post(review::reconcile_projection),
        )
        .route("/$/evidence/{ds}/holds", get(list_holds).post(acquire_hold))
        .route("/$/evidence/{ds}/holds/{id}", delete(release_hold))
        .route("/{ds}/claims/resolve", post(resolve))
        .route("/{ds}/claims", post(claims::propose))
        .route("/{ds}/claims/review", post(review::review))
        .route("/{ds}/claims/withdraw", post(review::withdraw))
        .route("/{ds}/claims/identities", post(review::identities))
        .route("/{ds}/claims/dependents", post(review::dependents))
}

mod claims;
mod review;

pub(crate) use claims::{caller_fence, principal_iri};
#[cfg(feature = "mcp")]
pub(crate) use claims::{propose_ingested, record_json};

/// The response body: the canonical settings, their digest, the registry revision and
/// the role graphs that are protected or detached.
fn body(status: SettingsStatus) -> ApiResult<Json<J>> {
    let settings = status.settings.canonical(&Control::none())?;
    Ok(Json(json!({
        "settings": settings.value(),
        "digest": status.digest,
        "revision": status.revision,
        "managed": status.managed,
        "detached": status.detached,
    })))
}

/// `GET /$/evidence/{ds}/settings`: the recorded settings, or the disabled defaults.
async fn get_settings(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    blocking(move || body(sparkles::evidence::settings(&ds.dataset)?)).await
}

/// `PUT /$/evidence/{ds}/settings`: record complete settings. A configuration that
/// would stop protecting a graph, change a field locked by `serve --settings`, or race
/// with another registry change is a `409` that writes nothing.
async fn put_settings(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &name)?;
    blocking(move || {
        let control = Control::none();
        let settings = sparkles::evidence::parse_settings(&bytes, &control)?;
        let lock = st.settings.write_lock(&ds.name, &crate::settings::EVIDENCE);
        let _g = lock.lock();
        let _declared = st.settings.hold_evidence_declarations();
        body(crate::settings::evidence::configure_complete(
            &st, &ds, &settings, &control,
        )?)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Detach {
    graph: String,
}

/// `POST /$/evidence/{ds}/detach` with `{"graph": IRI}`: ordinary writes can change the
/// graph until the settings are recorded again. Refused with `409 locked-by-config` when
/// `serve --settings` locks evidence enabled and locks a role or policy requiring `graph`.
async fn detach(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(bytes): AdminBody,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let request: Detach = serde_json::from_slice(&bytes).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid detach request: {e}"),
        )
    })?;
    let ds = dataset(&st, &name)?;
    blocking(move || {
        let lock = st.settings.write_lock(&ds.name, &crate::settings::EVIDENCE);
        let _g = lock.lock();
        let _declared = st.settings.hold_evidence_declarations();
        crate::settings::evidence::check_detach_locks(&st, &ds, &request.graph)?;
        body(sparkles::evidence::detach(&ds.dataset, &request.graph)?)
    })
    .await
}

const MAX_REAUTHENTICATE_BYTES: usize = 4 << 20;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReauthenticateRequest {
    graph: String,
    branch: Option<String>,
    records: Option<Vec<ReauthenticateRecordJson>>,
    if_head: Option<u64>,
    idempotency_key: Option<String>,
    #[serde(default)]
    dry_run: bool,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReauthenticateRecordJson {
    iri: String,
    record_digest: Option<String>,
}

/// `POST /$/evidence/{ds}/reauthenticate`: verify records written under an earlier
/// protection nonce in a protected evidence record graph against their retained
/// configuration-bound publication views and recorded digests, and mark the vouched
/// records under the graph's current protection nonce.
async fn reauthenticate(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    body: axum::body::Body,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let bytes = crate::http::read_admin_body_capped(
        body,
        &st.limits,
        MAX_REAUTHENTICATE_BYTES as u64,
        "re-authentication body limit",
    )
    .await?;
    let request: ReauthenticateRequest = serde_json::from_slice(&bytes).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid re-authentication request: {e}"),
        )
    })?;
    let bad_req = |field: &str, why: &dyn std::fmt::Display| {
        err(StatusCode::BAD_REQUEST, format!("{field}: {why}"))
    };
    let graph = oxrdf::NamedNode::new(&request.graph).map_err(|e| bad_req("graph", &e))?;
    let records = match request.records {
        None => None,
        Some(list) => {
            if list.is_empty() {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "records: records must not be empty when supplied; omit records to reconcile every record in the graph",
                ));
            }
            if list.len() > sparkles::evidence::MAX_REAUTHENTICATE_RECORDS {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "records: at most {} records",
                        sparkles::evidence::MAX_REAUTHENTICATE_RECORDS
                    ),
                ));
            }
            let mut parsed = Vec::with_capacity(list.len());
            for (i, item) in list.into_iter().enumerate() {
                let at = format!("records[{i}]");
                let iri = oxrdf::NamedNode::new(&item.iri)
                    .map_err(|e| bad_req(&format!("{at}.iri"), &e))?;
                let expected_digest = item
                    .record_digest
                    .as_deref()
                    .map(|d| {
                        d.parse::<sparkles::evidence::Sha256Digest>()
                            .map_err(|e| bad_req(&format!("{at}.recordDigest"), &e))
                    })
                    .transpose()?;
                parsed.push(sparkles::evidence::ReauthenticateRecord {
                    iri,
                    expected_digest,
                });
            }
            Some(parsed)
        }
    };
    if let Some(k) = &request.idempotency_key
        && (k.is_empty() || k.len() > 256)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "idempotencyKey: a key has 1 to 256 bytes",
        ));
    }
    let branch = request
        .branch
        .unwrap_or_else(|| sparkles::branch::MAIN.to_string());
    let (cancel, _cancel_on_drop) = crate::http::cancel_on_drop();
    let grant = crate::server_memory::current_grant();
    let res = blocking(move || -> ApiResult<J> {
        let _grant = grant;
        let main = crate::http::main_dataset(&st, &name)?;
        let here = crate::auth::on_branch(&main.name, &branch);
        if !p.can(&here, crate::auth::Level::Admin) {
            return Err(err(
                StatusCode::FORBIDDEN,
                format!("re-authentication needs admin on {here}"),
            ));
        }
        let logical = if branch == sparkles::branch::MAIN {
            main.clone()
        } else {
            st.branch_dataset(&main, &branch)?
        };
        crate::settings::evidence::require_reconciled(&st, &main)?;
        let caller = crate::http::caller::CallerContext::for_caller(&st, &logical, &p);
        let opts = caller.options_on(
            &crate::http::Params::empty(),
            &here,
            crate::auth::Endpoint::Update,
        );
        let control = Control {
            deadline: opts.timeout.map(|t| std::time::Instant::now() + t),
            ..Control::with_cancel(cancel)
        };
        let drift = crate::settings::evidence::DriftFence::capture(&st, &main)?;
        let fence = Arc::new(claims::CallerFence {
            st: st.clone(),
            p: p.clone(),
            drift,
        });
        let mut options = sparkles::evidence::ReauthenticateOptions::new(claims::principal_iri(&p));
        options.records = records;
        options.idempotency_key = request.idempotency_key;
        options.if_head = request.if_head;
        options.dry_run = request.dry_run;
        options.message = request
            .message
            .as_deref()
            .map(sparkles::annotations::validate_user_message)
            .transpose()?
            .flatten();
        options.author = crate::http::author(&p);
        options.write = opts.graphs.clone();
        options.authority = Some(fence.clone());
        let outcome = sparkles::evidence::reauthenticate(
            &main.dataset,
            &logical.dataset,
            &graph,
            &options,
            &control,
        )?;
        let mut out = json!({
            "operation": outcome.operation.as_str(),
            "graph": outcome.graph.as_str(),
            "committed": outcome.committed,
            "replayed": outcome.replayed,
            "commit": outcome.commit,
            "branchId": outcome.branch,
            "records": outcome.records.iter().map(|r| json!({
                "iri": r.iri.as_str(),
                "kind": kind_name(r.kind),
                "recordDigest": r.digest.to_string(),
                "receipt": r.receipt.as_str(),
                "alreadyAuthenticated": r.already_authenticated,
            })).collect::<Vec<_>>(),
        });
        if let Some(preview) = &outcome.preview {
            let commit = preview.receipt_commit();
            out["dryRun"] = json!({
                "wouldCommit": matches!(preview.outcome(), sparkles::preview::Outcome::Commit),
                "inserted": commit.inserted,
                "deleted": commit.deleted,
                "error": preview.error(),
            });
        }
        fence.check_uncommitted(outcome.committed)?;
        Ok(out)
    })
    .await;
    match res {
        Ok(value) => Ok(Json(value).into_response()),
        Err(error) if error.audit_code() == "authority-changed" => {
            Ok(crate::auth::routes::authority_changed_response())
        }
        Err(error) => Err(error),
    }
}

// ------------------------------------------------------------------ holds ------

/// The hold routes name commits of every branch, so they need `admin` on all of the
/// dataset, not only on `main`.
fn admin_everywhere(p: &Principal, ds: &str) -> ApiResult<()> {
    if p.admin_everywhere(ds) {
        return Ok(());
    }
    Err(err(
        StatusCode::FORBIDDEN,
        format!("source holds need admin on every branch and graph of /{ds}"),
    ))
}

/// The most holds one page lists.
const MAX_PAGE: usize = 1000;

/// A branch's name by its id, `None` for a deleted one.
fn branch_names(
    store: &sparkles::store::Store,
) -> ApiResult<std::collections::HashMap<uuid::Uuid, String>> {
    let mut names = std::collections::HashMap::new();
    names.insert(store.dataset_id(), sparkles::branch::MAIN.to_string());
    if store.branch_set().is_some() {
        for b in store.branches()? {
            names.insert(b.id, b.name);
        }
    }
    Ok(names)
}

fn hold_json(
    h: &sparkles::evidence::SourceHold,
    names: &std::collections::HashMap<uuid::Uuid, String>,
    for_dataset: Option<uuid::Uuid>,
) -> J {
    let mut out = json!({
        "id": h.id,
        "owner": h.owner.as_str(),
        "created": sparkles::commit::rfc3339_ms(h.created_ms),
        "commits": h.commits.iter().map(|c| json!({
            "branch": names.get(&c.branch_id),
            "branchId": c.branch_id,
            "commit": c.seq,
        })).collect::<Vec<_>>(),
    });
    if let Some(ds) = for_dataset {
        out["forDatasetId"] = json!(ds);
    }
    out
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListHolds {
    /// only the holds that name this branch (not `branch`, which selects the branch a
    /// request acts on)
    on_branch: Option<String>,
    /// the id after which the page starts
    after: Option<uuid::Uuid>,
    limit: Option<usize>,
}

/// `GET /$/evidence/{ds}/holds`: the evidence holds by id, a page at a time.
async fn list_holds(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Query(q): Query<ListHolds>,
) -> ApiResult<Json<J>> {
    admin_everywhere(&p, &name)?;
    let ds = dataset(&st, &name)?;
    let limit = q.limit.unwrap_or(MAX_PAGE);
    if limit == 0 || limit > MAX_PAGE {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("limit must be between 1 and {MAX_PAGE}"),
        ));
    }
    blocking(move || {
        let store = ds.dataset.store();
        let names = branch_names(store)?;
        let branch = match &q.on_branch {
            None => None,
            Some(b) => Some(branch_id(store, b)?),
        };
        let all = sparkles::evidence::hold_details(&ds.dataset)?;
        let held: usize = all.iter().map(|h| h.hold.commits.len()).sum();
        let mut page: Vec<J> = Vec::new();
        let mut next = None;
        for h in all.iter().filter(|h| {
            q.after.is_none_or(|a| h.hold.id > a)
                && branch.is_none_or(|b| h.hold.commits.iter().any(|c| c.branch_id == b))
        }) {
            if page.len() == limit {
                next = page.last().map(|p: &J| p["id"].clone());
                break;
            }
            page.push(hold_json(&h.hold, &names, h.for_dataset));
        }
        Ok(Json(json!({
            "holds": page,
            "next": next,
            "heldCommits": held,
            "maxCommits": sparkles::evidence::MAX_COMMITS,
        })))
    })
    .await
}

/// The id of branch `name` of `store`'s dataset.
fn branch_id(store: &sparkles::store::Store, name: &str) -> ApiResult<uuid::Uuid> {
    if name == sparkles::branch::MAIN {
        return Ok(store.dataset_id());
    }
    Ok(store.branch_info(name)?.id)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HeldCommit {
    branch: Option<String>,
    branch_id: Option<uuid::Uuid>,
    commit: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Acquire {
    id: Option<uuid::Uuid>,
    commits: Vec<HeldCommit>,
}

/// `POST /$/evidence/{ds}/holds` with `{"id"?, "commits": [{"branch" | "branchId",
/// "commit"}]}`: keep the commits readable. `201` with a new hold, `200` with the
/// existing one of the same id and commits.
async fn acquire_hold(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult {
    admin_everywhere(&p, &name)?;
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let request: Acquire = serde_json::from_slice(&bytes).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid hold request: {e}"),
        )
    })?;
    if request.commits.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "a hold names at least one commit",
        ));
    }
    if request.commits.len() > sparkles::evidence::MAX_COMMITS {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "a hold names at most {} commits",
                sparkles::evidence::MAX_COMMITS
            ),
        ));
    }
    let ds = dataset(&st, &name)?;
    blocking(move || {
        let store = ds.dataset.store();
        let mut commits = Vec::with_capacity(request.commits.len());
        for c in &request.commits {
            let branch_id = match (&c.branch, c.branch_id) {
                (Some(b), None) => branch_id(store, b)?,
                (None, Some(id)) => id,
                (None, None) => branch_id(store, sparkles::branch::MAIN)?,
                (Some(_), Some(_)) => {
                    return Err(err(
                        StatusCode::BAD_REQUEST,
                        "a held commit names its branch by branch or branchId, not both",
                    ));
                }
            };
            commits.push(sparkles::evidence::CommitRef {
                branch_id,
                seq: c.commit,
            });
        }
        let id = request.id.unwrap_or_else(uuid::Uuid::new_v4);
        let acquired = sparkles::evidence::acquire_hold(&ds.dataset, id, &commits)?;
        let names = branch_names(store)?;
        let status = if acquired.created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        Ok((status, Json(hold_json(&acquired.hold, &names, None))).into_response())
    })
    .await
}

/// `DELETE /$/evidence/{ds}/holds/{id}`: release the hold; `204`, or `404` when the
/// dataset has no evidence hold of that id.
async fn release_hold(
    State(st): St,
    Path((name, id)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    admin_everywhere(&p, &name)?;
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let id: uuid::Uuid = id
        .parse()
        .map_err(|_| err(StatusCode::BAD_REQUEST, format!("not a hold id: {id}")))?;
    let ds = dataset(&st, &name)?;
    blocking(move || {
        if sparkles::evidence::release_hold(&ds.dataset, id)? {
            Ok(StatusCode::NO_CONTENT.into_response())
        } else {
            Err(err(StatusCode::NOT_FOUND, format!("no evidence hold {id}")))
        }
    })
    .await
}

// ------------------------------------------------------------- resolution ------

use sparkles::evidence::resolve::{
    BlankAnchor, GraphIdentity, RecordKind, RecordRequest, Reference, Resolution, StoredFactRef,
    Verified,
};

/// The most bytes a resolution request body holds (spec C25 §8).
const MAX_RESOLVE_BYTES: usize = 16 << 20;
/// The most bytes of a reference key.
const MAX_KEY_BYTES: usize = 256;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolveRequest {
    references: Vec<ReferenceJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReferenceJson {
    key: String,
    stored_fact: Option<StoredFactJson>,
    record: Option<RecordJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredFactJson {
    dataset_id: uuid::Uuid,
    branch_id: uuid::Uuid,
    commit: u64,
    /// the named graph's IRI; absent or `null` for the default graph
    graph: Option<String>,
    /// one N-Triples 1.2 triple without its final `.`
    triple: String,
    reifier: Option<String>,
    import_map: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordJson {
    iri: String,
    #[serde(default)]
    kinds: Vec<String>,
    content_digest: Option<String>,
}

fn bad(field: String, why: impl std::fmt::Display) -> crate::http::ApiError {
    crate::http::err_code(
        StatusCode::BAD_REQUEST,
        "invalid-reference",
        format!("{field}: {why}"),
    )
}

fn named(field: &str, value: &str) -> ApiResult<oxrdf::NamedNode> {
    oxrdf::NamedNode::new(value).map_err(|e| bad(field.to_string(), e))
}

/// The record kind named `name` (`SourceRevision`, `Claim`, …).
fn record_kind(name: &str) -> Option<RecordKind> {
    use RecordKind::*;
    [
        SourceRevision,
        Rendition,
        Passage,
        EvidenceRef,
        Claim,
        EvidenceLink,
        Assessment,
        Note,
        Decision,
        Task,
        ReviewDecision,
        IdentityProposal,
        AcceptanceSupport,
        Withdrawal,
        Projection,
    ]
    .into_iter()
    .find(|k| {
        sparkles::evidence::resolve::kind_iri(*k).strip_prefix("urn:x-sparkles:evidence:")
            == Some(name)
    })
}

pub(crate) fn kind_name(kind: RecordKind) -> &'static str {
    let iri = sparkles::evidence::resolve::kind_iri(kind);
    iri.strip_prefix("urn:x-sparkles:evidence:").unwrap_or(iri)
}

/// One N-Triples 1.2 triple, `<s> <p> <o>`, without its final dot.
fn parse_triple(field: &str, text: &str) -> ApiResult<oxrdf::Triple> {
    let line = format!("{text} .\n");
    let mut quads =
        oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NTriples).for_slice(line.as_bytes());
    let quad = match quads.next() {
        Some(Ok(q)) => q,
        Some(Err(e)) => return Err(bad(field.to_string(), e)),
        None => return Err(bad(field.to_string(), "expected one triple")),
    };
    if quads.next().is_some() {
        return Err(bad(field.to_string(), "expected one triple"));
    }
    Ok(oxrdf::Triple::new(
        quad.subject,
        quad.predicate,
        quad.object,
    ))
}

/// A stored-fact reference of a request body, whose fields are named under `at`.
fn stored_fact_ref(at: &str, f: StoredFactJson) -> ApiResult<StoredFactRef> {
    let graph = match &f.graph {
        None => GraphIdentity::Default,
        Some(g) => GraphIdentity::Named(named(&format!("{at}.graph"), g)?),
    };
    let anchor = match (&f.reifier, &f.import_map) {
        (Some(_), Some(_)) => {
            return Err(bad(
                at.to_string(),
                "name a reifier or an import mapping, not both",
            ));
        }
        (Some(r), None) => Some(BlankAnchor::Reifier(named(&format!("{at}.reifier"), r)?)),
        (None, Some(m)) => Some(BlankAnchor::ImportMap(named(
            &format!("{at}.importMap"),
            m,
        )?)),
        (None, None) => None,
    };
    Ok(StoredFactRef {
        dataset: f.dataset_id,
        branch: f.branch_id,
        commit: f.commit,
        graph,
        expected: parse_triple(&format!("{at}.triple"), &f.triple)?,
        anchor,
    })
}
fn parse_references(request: ResolveRequest) -> ApiResult<Vec<(String, Reference)>> {
    use sparkles::evidence::resolve::MAX_REFERENCES;
    if request.references.len() > MAX_REFERENCES {
        return Err(bad(
            "references".into(),
            format!("at most {MAX_REFERENCES} references"),
        ));
    }
    let mut keys = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(request.references.len());
    for (i, r) in request.references.into_iter().enumerate() {
        let at = format!("references[{i}]");
        if r.key.is_empty() || r.key.len() > MAX_KEY_BYTES {
            return Err(bad(
                format!("{at}.key"),
                format!("a key has 1 to {MAX_KEY_BYTES} bytes"),
            ));
        }
        if !keys.insert(r.key.clone()) {
            return Err(bad(format!("{at}.key"), "keys are unique"));
        }
        let reference = match (r.stored_fact, r.record) {
            (Some(f), None) => {
                Reference::StoredFact(stored_fact_ref(&format!("{at}.storedFact"), f)?)
            }
            (None, Some(rec)) => {
                let at = format!("{at}.record");
                let mut kinds = Vec::new();
                for (j, k) in rec.kinds.iter().enumerate() {
                    let kind = record_kind(k).ok_or_else(|| {
                        bad(
                            format!("{at}.kinds[{j}]"),
                            format!("unknown record kind {k}"),
                        )
                    })?;
                    if !kinds.contains(&kind) {
                        kinds.push(kind);
                    }
                }
                let content_digest = match &rec.content_digest {
                    None => None,
                    Some(d) => Some(
                        d.parse()
                            .map_err(|e| bad(format!("{at}.contentDigest"), e))?,
                    ),
                };
                Reference::Record(RecordRequest {
                    iri: named(&format!("{at}.iri"), &rec.iri)?,
                    kinds,
                    content_digest,
                })
            }
            _ => {
                return Err(bad(
                    at,
                    "a reference has exactly one of storedFact and record",
                ));
            }
        };
        out.push((r.key, reference));
    }
    Ok(out)
}

fn graph_json(graph: &GraphIdentity) -> J {
    match graph {
        GraphIdentity::Default => J::Null,
        GraphIdentity::Named(n) => J::String(n.as_str().to_string()),
    }
}

fn verified_json(key: &str, v: &Verified) -> J {
    match v {
        Verified::Fact(f) => json!({
            "key": key,
            "storedFact": {
                "datasetId": f.dataset,
                "branchId": f.branch,
                "commit": f.commit,
                "servedBy": f.served_by,
                "graph": graph_json(&f.graph),
                "reifier": f.reifier.as_ref().map(|r| r.as_str()),
            },
        }),
        Verified::Record(r) => json!({
            "key": key,
            "record": {
                "iri": r.iri.as_str(),
                "kind": kind_name(r.kind),
                "graph": r.graph.as_str(),
                "receipt": {
                    "iri": r.receipt.iri.as_str(),
                    "datasetId": r.receipt.dataset,
                    "branchId": r.receipt.branch,
                    "commit": r.receipt.commit,
                },
                "contentDigest": r.content_digest.map(|d| d.to_string()),
                "recordDigest": r.record_digest.map(|d| d.to_string()),
                "span": r.span.as_ref().map(|s| json!({
                    "rendition": s.rendition.as_str(),
                    "start": s.start,
                    "end": s.end,
                    "textDigest": s.text_digest.to_string(),
                })),
            },
        }),
    }
}

/// `POST /{ds}/claims/resolve` with `{"references": [{"key", "storedFact" | "record"}]}`:
/// verify each reference in order. `200` with every verified reference, or the first
/// reference that does not verify with its code: `422` for `evidence-unavailable`,
/// `incomplete-evidence`, `unanchored-evidence`, `span-mismatch` and
/// `origin-not-reproduced`, and `409` for `immutable-record-conflict`. Records resolve
/// at the current state of the request's branch.
async fn resolve(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(bytes): AdminBody,
) -> ApiResult {
    run_http("resolve", st, name, p, bytes).await
}

fn resolve_now(
    st: Arc<AppState>,
    name: String,
    p: Principal,
    bytes: axum::body::Bytes,
    execution: Execution,
) -> ApiResult<J> {
    if bytes.len() > MAX_RESOLVE_BYTES {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("a resolution request holds at most {MAX_RESOLVE_BYTES} bytes"),
        ));
    }
    let request: ResolveRequest = serde_json::from_slice(&bytes).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid resolution request: {e}"),
        )
    })?;
    let references = parse_references(request)?;
    let branch = execution.branch.clone();
    let logical = execution.dataset(&st, &name)?;
    let main = if branch == sparkles::branch::MAIN {
        logical.clone()
    } else {
        crate::http::main_dataset(&st, &name)?
    };
    use crate::auth::{Endpoint, on_branch};
    let here = on_branch(&main.name, &branch);
    let opts = crate::http::caller::CallerContext::for_caller(&st, &logical, &p).options_on(
        &crate::http::Params::empty(),
        &here,
        Endpoint::Query,
    );
    let control = execution.control(&opts);
    let mut resolution = Resolution::new(control)?;
    // What the caller may read on a dataset and branch, by their current names. One
    // policy per dataset and branch serves the whole request, so that its references
    // share prepared views.
    type Policy = Option<Arc<sparkles::access::GraphAccess>>;
    let mut policies: std::collections::HashMap<(uuid::Uuid, String), Policy> =
        std::collections::HashMap::new();
    let mut access = |ds: &sparkles::Dataset, branch: &str| -> Policy {
        policies
            .entry((ds.dataset_id(), branch.to_string()))
            .or_insert_with(|| policy(&st, &p, ds, branch))
            .clone()
    };
    let mut resolved = Vec::with_capacity(references.len());
    for (key, reference) in &references {
        let one = [(key.clone(), reference.clone())];
        match resolution.all(
            Some(&st.catalog),
            &main.dataset,
            &logical.dataset,
            &one,
            &mut access,
        ) {
            Ok(mut v) => resolved.push(verified_json(key, &v.remove(0))),
            Err(sparkles::Error::Managed(m)) if sparkles::evidence::resolve::is_outcome(m.code) => {
                let status =
                    StatusCode::from_u16(m.status()).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY);
                return Err(crate::http::err_body(
                    status,
                    json!({ "error": m.message, "code": m.code, "reference": key }),
                ));
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(json!({ "resolved": resolved }))
}

/// What `p` may read on branch `branch` of `ds` through the query endpoint, by their
/// current names: `None` when it may read nothing there.
pub(crate) fn policy(
    st: &AppState,
    p: &Principal,
    ds: &sparkles::Dataset,
    branch: &str,
) -> Option<Arc<sparkles::access::GraphAccess>> {
    use crate::auth::{Endpoint, Level};
    let name = ds.name()?;
    let server = st.get(name)?;
    if server.dataset.dataset_id() != ds.dataset_id() {
        return None;
    }
    p.active_grants(name, branch, Endpoint::Query, Level::Read, None)
        .map(|grants| grants.access)
}

/// Resolve `(main, logical)` together with `branch` name so the authorized branch name
/// and the bound branch UUID always refer to the exact same live branch before any grants
/// are minted. Refuses cross-dataset handles, sibling branch handles, or unregistered
/// name/UUID mismatches.
#[allow(dead_code)]
fn resolve_branch_target(
    st: &AppState,
    main: &crate::state::Dataset,
    logical: &crate::state::Dataset,
    branch: &str,
) -> ApiResult<(uuid::Uuid, uuid::Uuid)> {
    if main.dataset.store().is_branch() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "main dataset handle must not be a branch",
        ));
    }
    let dataset_id = main.dataset.dataset_id();
    if let Some(registered) = st.get(&main.name)
        && registered.dataset.dataset_id() != dataset_id
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "main dataset handle does not match registered dataset name",
        ));
    }
    if logical.dataset.store().owner_dataset_id() != dataset_id {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "logical branch handle belongs to a different dataset",
        ));
    }
    let logical_branch_id = logical.dataset.store().branch_id();
    let authorized_branch_id = if branch == sparkles::branch::MAIN {
        if logical.dataset.store().is_branch() || logical_branch_id != dataset_id {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "logical branch handle {logical_branch_id} does not match authorized branch '{branch}'"
                ),
            ));
        }
        dataset_id
    } else {
        let resolved = main.dataset.store().branch_id_of(branch)?;
        if !logical.dataset.store().is_branch() || logical_branch_id != resolved {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "logical branch handle {logical_branch_id} does not match authorized branch '{branch}' ({resolved})"
                ),
            ));
        }
        resolved
    };
    Ok((dataset_id, authorized_branch_id))
}

/// Build an authorized, commit-pinned [`sparkles::evidence::ReadContractRequest`] for
/// `p` on `(main, logical)` / `execution.branch`, resolving the authorized branch name
/// and UUID together before minting grants and attaching [`caller_fence`].
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn read_contract_for(
    st: &Arc<AppState>,
    main: &crate::state::Dataset,
    logical: &crate::state::Dataset,
    p: &Principal,
    execution: &Execution,
    at: sparkles::history::At,
    policies: sparkles::evidence::PolicySelection,
    bitemporal: sparkles::evidence::BitemporalSelection,
) -> ApiResult<sparkles::evidence::ReadContractRequest> {
    use crate::auth::{Endpoint, Level, on_branch};
    let (dataset_id, branch_id) = resolve_branch_target(st, main, logical, &execution.branch)?;
    let Some(grants) = p.active_grants_for_target(
        &main.name,
        &execution.branch,
        dataset_id,
        branch_id,
        Endpoint::Query,
        Level::Read,
        Some(sparkles::evidence::resolve::MEMORY_BYTES),
    ) else {
        return Err(err(
            StatusCode::FORBIDDEN,
            format!("read access to /{} required", main.name),
        ));
    };
    let here = on_branch(&main.name, &execution.branch);
    let opts = crate::http::caller::CallerContext::for_caller(st, logical, p).options_on(
        &crate::http::Params::empty(),
        &here,
        Endpoint::Query,
    );
    let mut req = sparkles::evidence::ReadContractRequest::new(
        sparkles::evidence::StatePin::on_branch(sparkles::evidence::BranchPin::id(branch_id), at),
        grants,
    );
    req.authority = Some(caller_fence(st.clone(), main, p.clone())?);
    req.policies = policies;
    req.bitemporal = bitemporal;
    req.control = execution.control(&opts);
    Ok(req)
}

/// Build an authorized, commit-preconditioned [`sparkles::evidence::WriteContractRequest`]
/// for `p` on `(main, logical)` / `execution.branch`, resolving the authorized branch
/// name and UUID together before minting grants and attaching [`caller_fence`].
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn write_contract_for(
    st: &Arc<AppState>,
    main: &crate::state::Dataset,
    logical: &crate::state::Dataset,
    p: &Principal,
    execution: &Execution,
    mut precondition: sparkles::evidence::WritePrecondition,
    message: Option<String>,
) -> ApiResult<sparkles::evidence::WriteContractRequest> {
    use crate::auth::{Endpoint, Level, on_branch};
    let (dataset_id, branch_id) = resolve_branch_target(st, main, logical, &execution.branch)?;
    if let Some(expected_ds) = precondition.expected_dataset
        && expected_ds != dataset_id
    {
        return Err(err(
            StatusCode::PRECONDITION_FAILED,
            format!("expected dataset {expected_ds}, found {dataset_id}"),
        ));
    }
    if let Some(expected_branch) = precondition.expected_branch
        && expected_branch != branch_id
    {
        return Err(err(
            StatusCode::PRECONDITION_FAILED,
            format!("expected branch {expected_branch}, found {branch_id}"),
        ));
    }
    precondition.expected_dataset = Some(dataset_id);
    precondition.expected_branch = Some(branch_id);
    let Some(grants) = p.active_grants_for_target(
        &main.name,
        &execution.branch,
        dataset_id,
        branch_id,
        Endpoint::Update,
        Level::Write,
        None,
    ) else {
        return Err(err(
            StatusCode::FORBIDDEN,
            format!("write access to /{} required", main.name),
        ));
    };
    let here = on_branch(&main.name, &execution.branch);
    let opts = crate::http::caller::CallerContext::for_caller(st, logical, p).options_on(
        &crate::http::Params::empty(),
        &here,
        Endpoint::Update,
    );
    let mut req = sparkles::evidence::WriteContractRequest::new(
        principal_iri(p),
        sparkles::evidence::BranchPin::id(branch_id),
        grants,
    );
    req.authority = Some(caller_fence(st.clone(), main, p.clone())?);
    req.precondition = precondition;
    req.message = message.map(Arc::from);
    req.author = crate::http::author(p);
    req.control = execution.control(&opts);
    Ok(req)
}

/// Transport context captured before entering a blocking worker. Evidence keeps its
/// own shared preparation allowance; the admitted grant stays alive for the operation.
pub(crate) struct Execution {
    pub(crate) branch: String,
    pub(crate) cancel: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) deadline: Option<std::time::Instant>,
    pub(crate) grant: Option<Arc<sparkles::sparql::pool::PoolGrant>>,
}

impl Execution {
    fn dataset(&self, st: &AppState, name: &str) -> ApiResult<Arc<crate::state::Dataset>> {
        let main = crate::http::main_dataset(st, name)?;
        if self.branch == sparkles::branch::MAIN {
            Ok(main)
        } else {
            Ok(st.branch_dataset(&main, &self.branch)?)
        }
    }

    fn control(&self, opts: &sparkles::sparql::QueryOptions) -> Control {
        let server = opts.timeout.map(|t| std::time::Instant::now() + t);
        Control {
            deadline: match (server, self.deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
            ..Control::with_cancel(self.cancel.clone())
        }
    }
}

/// One typed operation shared by HTTP and MCP. Both transports perform their endpoint
/// check; record access and protected writes are checked here by the existing writer.
/// Refuses with `409 evidence-settings-drift` while the declared and recorded evidence
/// settings differ.
pub(crate) fn execute(
    operation: &str,
    st: Arc<AppState>,
    name: String,
    principal: Principal,
    bytes: axum::body::Bytes,
    execution: Execution,
) -> ApiResult<J> {
    // Keep admission ownership even when the caller drops its transport future.
    let _grant = execution.grant.clone();
    if st.read_only
        && matches!(
            operation,
            "propose" | "review" | "withdraw" | "rebuild-identities"
        )
    {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let main = crate::http::main_dataset(&st, &name)?;
    if matches!(
        operation,
        "propose" | "review" | "withdraw" | "rebuild-identities"
    ) {
        crate::settings::evidence::require_reconciled(&st, &main)?;
        return match operation {
            "propose" => claims::propose_now(st, name, principal, bytes, execution),
            "review" => review::review_now(st, name, principal, bytes, execution),
            "withdraw" => review::withdraw_now(st, name, principal, bytes, execution),
            "rebuild-identities" => {
                review::rebuild_identities_now(st, name, principal, bytes, execution)
            }
            _ => unreachable!("unregistered evidence write"),
        };
    }
    let fence = crate::settings::evidence::DriftFence::capture(&st, &main)?;
    let result = match operation {
        "resolve" => resolve_now(st.clone(), name, principal, bytes, execution),
        "identities" => review::identities_now(st.clone(), name, principal, bytes, execution),
        "dependents" => review::dependents_now(st.clone(), name, principal, bytes, execution),
        _ => unreachable!("unregistered evidence read"),
    };
    let _declared = st.settings.hold_evidence_declarations();
    fence.check(&st)?;
    result
}

async fn run_http(
    operation: &'static str,
    st: Arc<AppState>,
    name: String,
    principal: Principal,
    bytes: axum::body::Bytes,
) -> ApiResult {
    let (cancel, _cancel_on_drop) = crate::http::cancel_on_drop();
    let execution = Execution {
        branch: crate::http::branches::current()
            .unwrap_or_else(|| sparkles::branch::MAIN.to_string()),
        cancel,
        deadline: None,
        grant: crate::server_memory::current_grant(),
    };
    match blocking(move || execute(operation, st, name, principal, bytes, execution)).await {
        Ok(value) => Ok(Json(value).into_response()),
        Err(error) if error.audit_code() == "authority-changed" => {
            Ok(crate::auth::routes::authority_changed_response())
        }
        Err(error)
            if operation == "resolve"
                && sparkles::evidence::resolve::is_outcome(error.audit_code()) =>
        {
            // Reference outcomes have always used the resolver's exact JSON body,
            // including its key, without decorating it with a per-request id.
            let (status, body) = error.into_parts();
            Ok((status, Json(body)).into_response())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    use crate::auth::{Access, Endpoint, Grants, Kind, Level, Restricted, Scheme};
    use crate::state::DbType;
    use sparkles::access::AuthorizedTarget;
    use sparkles::evidence::{BitemporalSelection, BranchPin, PolicySelection, WritePrecondition};
    use sparkles::history::At;
    use sparkles::store::StoreOptions;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    fn exec_on(branch: &str) -> Execution {
        Execution {
            branch: branch.to_string(),
            cancel: Arc::new(AtomicBool::new(false)),
            deadline: None,
            grant: None,
        }
    }

    #[test]
    fn contract_adapters_reject_sibling_branch_handle_for_branch_scoped_principal() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        st.attach("wiki", DbType::Persistent, None).unwrap();
        let main = st.get("wiki").unwrap();
        main.dataset
            .create_branch("allowed", &Default::default())
            .unwrap();
        main.dataset
            .create_branch("secret", &Default::default())
            .unwrap();
        let allowed_ds = st.branch_dataset(&main, "allowed").unwrap();
        let secret_ds = st.branch_dataset(&main, "secret").unwrap();

        let grants = Grants {
            restricted: vec![Restricted {
                dataset: "wiki".into(),
                level: Level::Write,
                graphs: None,
                endpoints: Some(vec![Endpoint::Query, Endpoint::Update]),
                lifts: Vec::new(),
                branches: Some(vec!["allowed".into()]),
                server_models: false,
                views: Vec::new(),
            }],
            ..Default::default()
        };
        let principal = Principal::new(Kind::User, "alice", Scheme::Basic, Access::of(grants));

        // Supplying sibling branch handle `secret_ds` while `execution.branch` names
        // the authorized branch `"allowed"` must fail closed in BOTH adapters.
        let bad_read = read_contract_for(
            &st,
            &main,
            &secret_ds,
            &principal,
            &exec_on("allowed"),
            At::Head,
            PolicySelection::default(),
            BitemporalSelection::default(),
        );
        assert_eq!(
            bad_read
                .err()
                .expect("read_contract_for must reject sibling branch handle mismatch")
                .into_parts()
                .0,
            StatusCode::BAD_REQUEST
        );

        let bad_write = write_contract_for(
            &st,
            &main,
            &secret_ds,
            &principal,
            &exec_on("allowed"),
            WritePrecondition::default(),
            None,
        );
        assert_eq!(
            bad_write
                .err()
                .expect("write_contract_for must reject sibling branch handle mismatch")
                .into_parts()
                .0,
            StatusCode::BAD_REQUEST
        );

        // Supplying `main` handle for branch `"allowed"` also fails closed.
        assert!(
            read_contract_for(
                &st,
                &main,
                &main,
                &principal,
                &exec_on("allowed"),
                At::Head,
                PolicySelection::default(),
                BitemporalSelection::default(),
            )
            .is_err()
        );
        assert!(
            write_contract_for(
                &st,
                &main,
                &main,
                &principal,
                &exec_on("allowed"),
                WritePrecondition::default(),
                None,
            )
            .is_err()
        );

        // Naming `"secret"` directly with `secret_ds` fails authorization (403).
        let denied_read = read_contract_for(
            &st,
            &main,
            &secret_ds,
            &principal,
            &exec_on("secret"),
            At::Head,
            PolicySelection::default(),
            BitemporalSelection::default(),
        );
        assert_eq!(
            denied_read
                .err()
                .expect("unauthorized secret branch read")
                .into_parts()
                .0,
            StatusCode::FORBIDDEN
        );

        let denied_write = write_contract_for(
            &st,
            &main,
            &secret_ds,
            &principal,
            &exec_on("secret"),
            WritePrecondition::default(),
            None,
        );
        assert_eq!(
            denied_write
                .err()
                .expect("unauthorized secret branch write")
                .into_parts()
                .0,
            StatusCode::FORBIDDEN
        );

        // Matching name `"allowed"` and handle `allowed_ds` succeeds and binds both
        // target identity and branch pin to `allowed_ds`'s UUID.
        let expected_target = AuthorizedTarget {
            dataset_id: main.dataset.dataset_id(),
            branch_id: allowed_ds.dataset.store().branch_id(),
        };
        let ok_read = read_contract_for(
            &st,
            &main,
            &allowed_ds,
            &principal,
            &exec_on("allowed"),
            At::Head,
            PolicySelection::default(),
            BitemporalSelection::default(),
        )
        .ok()
        .expect("matching allowed branch read contract");
        assert_eq!(ok_read.grants.target, Some(expected_target));
        assert_eq!(ok_read.pin.branch, BranchPin::Id(expected_target.branch_id));

        let ok_write = write_contract_for(
            &st,
            &main,
            &allowed_ds,
            &principal,
            &exec_on("allowed"),
            WritePrecondition::default(),
            None,
        )
        .ok()
        .expect("matching allowed branch write contract");
        assert_eq!(ok_write.grants.target, Some(expected_target));
        assert_eq!(ok_write.branch, BranchPin::Id(expected_target.branch_id));
        assert_eq!(
            ok_write.precondition.expected_branch,
            Some(expected_target.branch_id)
        );
    }
}
