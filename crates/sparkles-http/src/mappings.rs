//! Stored mappings (spec F19 §2.2 and §8): `/$/mappings/{ds}[/{name}[/versions]]`
//! manages them and `POST /{ds}/mappings/{name}/run` runs one into the dataset.
//!
//! A stored mapping's body is its text, with `Content-Type` naming its kind. A run
//! reads the multipart file parts its logical sources name and the server's
//! connections (the `connections` settings kind), and commits once. `mode=replace`
//! replaces the constant graphs the mapping writes in that commit, so a refresh of a
//! materialized copy changes only what changed.

use super::tabular::{self, Ctx, Mappings};
use super::{
    AdminBody, ApiError, ApiResult, BodyBudget, Params, St, Target, blocking, conditional,
    content_type, dataset, err, write_error, write_response,
};
use axum::Extension;
use axum::Json;
use axum::extract::{Multipart, Path};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::IntoResponse;
use serde_json::{Value as J, json};
use sparkles::Error;
use sparkles::access::authority::AuthorityHold;
use sparkles::branch::MAIN;
use sparkles::guard::{PublishHook, WriteOptions};
use sparkles::managed::{ManagedError, ManagedErrorKind};
use sparkles::mapping::MappingKind;
use sparkles::stored_mappings::{Change, Definition, LastRun, Stored};
use sparkles_runtime::auth::{Endpoint, Level, Principal, on_branch};
use sparkles_runtime::state::{AppState, BranchScope, Dataset, Task, TaskHandle, TaskStarter};
use std::path::PathBuf;
use std::sync::Arc;

/// The kind of the tasks of stored mapping runs.
pub(super) const TASK: &str = "mapping";

fn not_found(ds: &str, name: &str) -> ApiError {
    err(
        StatusCode::NOT_FOUND,
        format!("no stored mapping '{name}' in /{ds}"),
    )
}

fn etag(v: u64) -> HeaderValue {
    HeaderValue::from_str(&format!("\"v{v}\"")).unwrap_or(HeaderValue::from_static("\"v0\""))
}

/// The connections a mapping names that the server does not declare.
fn missing_connections(st: &sparkles_runtime::state::AppState, names: &[String]) -> Vec<String> {
    let have = sparkles_runtime::settings::connections::effective(st);
    names
        .iter()
        .filter(|n| {
            // an R2RML mapping's default connection is the only one, or `default`
            if n.is_empty() {
                !(have.len() == 1 || have.iter().any(|c| c.name == "default"))
            } else {
                !have
                    .iter()
                    .any(|c| &c.name == *n || c.jdbc_dsn.as_deref() == Some(n.as_str()))
            }
        })
        .map(|n| {
            if n.is_empty() {
                "the default connection of an R2RML mapping".to_string()
            } else {
                format!("connection {n:?}")
            }
        })
        .collect()
}

/// A stored mapping as JSON: its name, kind, description, version, the check's summary
/// and the last run; the text unless `text` is false.
fn stored_json(
    st: &sparkles_runtime::state::AppState,
    ds: &Dataset,
    name: &str,
    s: &Stored,
    text: bool,
) -> J {
    let mut j = json!({
        "name": name,
        "dataset": ds.name,
        "kind": s.definition.kind,
        "version": s.version,
    });
    if let Some(d) = &s.definition.description {
        j["description"] = d.clone().into();
    }
    if text {
        j["text"] = s.definition.text.clone().into();
    }
    if let Ok(mut summary) = s.definition.check() {
        for c in missing_connections(st, &summary.connections) {
            summary.warnings.push(format!(
                "the mapping reads {c}, which the server's connections settings do not declare; a run fails until they do"
            ));
        }
        j["summary"] = serde_json::to_value(summary).unwrap_or_default();
    }
    if let Some(r) = ds.dataset.mappings().last_run(name) {
        j["lastRun"] = serde_json::to_value(r).unwrap_or_default();
    }
    j
}

/// `GET /$/mappings/{ds}`
pub(super) async fn list(st: St, Path(ds_name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    let mappings: Vec<J> = ds
        .dataset
        .mappings()
        .list()
        .into_iter()
        .map(|(name, s, _)| {
            let mut j = stored_json(&st, &ds, &name, &s, false);
            if let Some(o) = j.as_object_mut() {
                o.remove("dataset");
            }
            j
        })
        .collect();
    let mut out = json!({ "dataset": ds.name, "mappings": mappings });
    if let Some(e) = ds.dataset.mappings().error() {
        out["warning"] = e.into();
    }
    Ok(Json(out))
}

fn version_param(params: &Params) -> ApiResult<Option<u64>> {
    params
        .get("version")
        .map(|v| {
            v.trim_start_matches('v')
                .parse::<u64>()
                .map_err(|_| err(StatusCode::BAD_REQUEST, "version must be a version number"))
        })
        .transpose()
}

/// `GET /$/mappings/{ds}/{name}`: the JSON description with the text, or the text
/// alone with the kind's media type when the client asks for it.
pub(super) async fn get_mapping(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &ds_name)?;
    let version = version_param(&Params::from_query(&uri))?;
    let s = ds
        .dataset
        .mappings()
        .get(&name, version)
        .ok_or_else(|| not_found(&ds.name, &name))?;
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mut r = match s.definition.kind() {
        Ok(k) if accept.contains(k.media_type()) => (
            [(header::CONTENT_TYPE, k.media_type())],
            s.definition.text.clone(),
        )
            .into_response(),
        _ => Json(stored_json(&st, &ds, &name, &s, true)).into_response(),
    };
    r.headers_mut()
        .insert(header::ETAG, etag(s.version.version));
    Ok(r)
}

/// `GET /$/mappings/{ds}/{name}/versions`
pub(super) async fn versions(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &ds_name)?;
    let v = ds
        .dataset
        .mappings()
        .versions(&name)
        .ok_or_else(|| not_found(&ds.name, &name))?;
    Ok(Json(
        json!({ "dataset": ds.name, "name": name, "versions": v }),
    ))
}

/// The version an `If-Match` or `If-None-Match: *` header requires (`Some(0)`: none).
fn precondition(headers: &HeaderMap, exists: bool) -> ApiResult<Option<u64>> {
    let text = |h| headers.get(h).and_then(|v: &HeaderValue| v.to_str().ok());
    if let Some(m) = text(header::IF_NONE_MATCH) {
        return if m.trim() == "*" {
            Ok(Some(0))
        } else {
            Err(err(
                StatusCode::BAD_REQUEST,
                "If-None-Match takes * only here",
            ))
        };
    }
    let Some(m) = text(header::IF_MATCH) else {
        return Ok(None);
    };
    let m = m.trim();
    if m == "*" {
        return if exists {
            Ok(None)
        } else {
            Err(err(
                StatusCode::PRECONDITION_FAILED,
                "the stored mapping does not exist",
            ))
        };
    }
    m.trim_start_matches("W/")
        .trim_matches('"')
        .strip_prefix('v')
        .and_then(|v| v.parse::<u64>().ok())
        .map(Some)
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "If-Match must be a version tag such as \"v3\"",
            )
        })
}

/// `PUT /$/mappings/{ds}/{name}`: the mapping text, with `Content-Type` naming its kind
/// (or `kind=`), `description=` and `Sparkles-Commit-Message`.
pub(super) async fn put_mapping(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &ds_name)?;
    let params = Params::from_query(&uri);
    let ct = content_type(&headers);
    let kind = match params.get("kind") {
        Some(k) => MappingKind::parse(k).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("kind {k:?}: use rml, yarrrml, csvw or template"),
            )
        })?,
        None => MappingKind::from_media_type(&ct).ok_or_else(|| {
            err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                format!(
                    "send the mapping as text/turtle (R2RML, RML), application/yaml (YARRRML), application/csvm+json (CSVW) or application/sparql-query (a template), not {ct:?}"
                ),
            )
        })?,
    };
    let text = String::from_utf8(body.to_vec())
        .map_err(|_| err(StatusCode::BAD_REQUEST, "the mapping is not UTF-8"))?;
    let description = params.get("description").map(str::to_string);
    if description
        .as_ref()
        .is_some_and(|d| d.len() > 1024 || d.chars().any(char::is_control))
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "description must be at most 1024 bytes without control characters",
        ));
    }
    let message = super::commit_message_header(&headers)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    let if_version = precondition(&headers, ds.dataset.mappings().get(&name, None).is_some())?;
    let author = (!p.name.is_empty()).then(|| p.name.to_string());
    blocking(move || {
        let change = Change {
            author,
            message,
            dataset_commit: Some(ds.store.snapshot().commit),
            if_version,
        };
        let def = Definition {
            kind: kind.name().to_string(),
            text,
            description,
        };
        let saved = ds.dataset.mappings().put(&name, def, change)?;
        let status = if saved.created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        let mut body = stored_json(&st, &ds, &name, &saved.stored, false);
        body["changed"] = saved.changed.into();
        let mut r = (status, Json(body)).into_response();
        r.headers_mut()
            .insert(header::ETAG, etag(saved.stored.version.version));
        Ok(r)
    })
    .await
}

/// `DELETE /$/mappings/{ds}/{name}`
pub(super) async fn delete_mapping(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &ds_name)?;
    let exists = ds.dataset.mappings().get(&name, None).is_some();
    let if_version = precondition(&headers, exists)?.filter(|v| *v > 0);
    blocking(move || {
        if ds.dataset.mappings().delete(&name, if_version)? {
            Ok(StatusCode::NO_CONTENT.into_response())
        } else {
            Err(not_found(&ds.name, &name))
        }
    })
    .await
}

/// Spool the file parts of a multipart body into `dir`, as `{n}-{name}` so that the
/// conversion matches them to the mapping's sources by name.
async fn spool_files(
    request: axum::extract::Request,
    st: &sparkles_runtime::state::AppState,
    dir: &std::path::Path,
) -> ApiResult<Vec<PathBuf>> {
    use axum::extract::FromRequest;
    let mut files = Vec::new();
    let mut budget = BodyBudget::new(&st.limits);
    let mp_err = |e: axum::extract::multipart::MultipartError| err(e.status(), e.body_text());
    let mut mp = Multipart::from_request(request, &())
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    while let Some(mut field) = mp.next_field().await.map_err(mp_err)? {
        let Some(fname) = field.file_name().map(str::to_string) else {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "part {:?} has no file name; a run takes the files its mapping reads, named as the mapping names them",
                    field.name().unwrap_or("")
                ),
            ));
        };
        let fname = std::path::Path::new(&fname)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .filter(|f| !f.is_empty())
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, "a part has an empty file name"))?;
        let path = dir.join(format!("{}-{fname}", files.len()));
        let io = |e: std::io::Error| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        let mut out = std::io::BufWriter::new(std::fs::File::create(&path).map_err(io)?);
        while let Some(chunk) = field.chunk().await.map_err(mp_err)? {
            budget.read(chunk.len())?;
            budget.disk_buffered(dir, chunk.len(), &mut out)?;
            std::io::Write::write_all(&mut out, &chunk).map_err(io)?;
        }
        std::io::Write::flush(&mut out).map_err(io)?;
        files.push(path);
    }
    Ok(files)
}

/// A dataset's id and an action of a test on it.
#[cfg(test)]
type ConvertedHook = (uuid::Uuid, Box<dyn FnOnce() + Send>);

/// Actions of tests, each run once when a run on its dataset has converted its sources.
#[cfg(test)]
pub(super) static CONVERTED: parking_lot::Mutex<Vec<ConvertedHook>> =
    parking_lot::Mutex::new(Vec::new());

#[cfg(test)]
fn converted_hook(dataset: uuid::Uuid) {
    let hook = {
        let mut hooks = CONVERTED.lock();
        let at = hooks.iter().position(|(id, _)| *id == dataset);
        at.map(|i| hooks.remove(i).1)
    };
    if let Some(hook) = hook {
        hook();
    }
}

thread_local! {
    /// The authority guard of the mapping commit that this thread is making.
    static AUTHORITY: std::cell::RefCell<Option<AuthorityHold>> =
        const { std::cell::RefCell::new(None) };
}

/// Releases the authority guard a commit kept in [`AUTHORITY`].
struct Held;

impl Drop for Held {
    fn drop(&mut self) {
        let hold = AUTHORITY.try_with(|a| a.borrow_mut().take());
        drop(hold);
    }
}

/// What a run was accepted with: the caller whose grants were checked, and the name and
/// rename epoch of the branch they were checked on. The store holds the branch's id. The
/// run may wait in the task queue, so it checks all of it again before it reads the
/// dataset and when it publishes.
#[derive(Clone)]
struct Accepted {
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    principal: Option<Principal>,
    branch: (String, u64),
}

impl Accepted {
    /// The branch `ds` of the request and `principal` on it. Fails when the branch has
    /// another name than the one the request chose, since its grants go by that name.
    fn capture(
        st: &Arc<AppState>,
        ds: &Arc<Dataset>,
        principal: Option<Principal>,
    ) -> ApiResult<Accepted> {
        let selected = super::branches::current().unwrap_or_else(|| MAIN.to_string());
        let branch = ds
            .store
            .branch_identity()
            .filter(|(name, _)| *name == selected)
            .ok_or_else(|| {
                super::err_code(
                    StatusCode::CONFLICT,
                    "branch-changed",
                    format!("branch {selected} changed before the run started; retry"),
                )
            })?;
        Ok(Accepted {
            st: st.clone(),
            ds: ds.clone(),
            principal: principal.map(|p| p.on_branch(Some(&branch.0))),
            branch,
        })
    }

    /// Whether the branch still has the name it was accepted under, without a rename in
    /// between.
    fn check_branch(&self) -> sparkles::Result<()> {
        if self.ds.store.branch_identity().as_ref() == Some(&self.branch) {
            return Ok(());
        }
        Err(Error::PreconditionFailed(
            "the branch of the mapping run was renamed or deleted; nothing was written".into(),
        ))
    }

    /// The error `e` of the run's commit. The writer of a deleted branch refuses the
    /// commit before the publish hooks run, which is the same refusal as theirs.
    fn refusal(&self, e: Error) -> Error {
        let closed = match &e {
            Error::Branch(b) => b.code == "no-such-branch",
            Error::Poisoned => true,
            _ => false,
        };
        match self.check_branch() {
            Err(changed) if closed => changed,
            _ => e,
        }
    }

    /// Whether the branch, the grants and the caller's credential are those the run was
    /// accepted with.
    fn check(&self) -> sparkles::Result<()> {
        self.check_branch()?;
        if self
            .principal
            .as_ref()
            .is_some_and(|p| !self.st.access_current(p))
        {
            return Err(ManagedError::error(
                ManagedErrorKind::AuthorityChanged,
                "authorization changed before the mapping run completed; nothing was written",
            ));
        }
        Ok(())
    }

    /// The shared fence that keeps grants and credentials as they are, once the caller's
    /// are checked under it.
    fn hold(&self) -> sparkles::Result<Option<AuthorityHold>> {
        #[cfg(feature = "auth")]
        if let (Some(auth), Some(p)) = (&self.st.auth, &self.principal) {
            return auth
                .verify_principal_authority(p)
                .map_err(sparkles_runtime::auth::AuthorityFailure::into_managed_error);
        }
        Ok(None)
    }

    /// Make the commit of `opts`, which this thread must run, check the grants and the
    /// branch right before it publishes. The authority guard is taken inside the commit,
    /// before the branch metadata gate as evidence commits take it, and kept until the
    /// returned [`Held`] drops, so a revocation waits for the publication. Renames wait
    /// on the gate that the branch check runs under.
    fn fence(&self, opts: &mut WriteOptions) -> Held {
        let (caller, thread) = (self.clone(), std::thread::current().id());
        let authority = PublishHook::new(move || {
            // Drop the guard of an earlier attempt first. Taking a second one while an
            // update waits for the first would never return.
            let prior = AUTHORITY.with(|a| a.borrow_mut().take());
            drop(prior);
            let hold = caller.hold()?;
            // on any other thread nothing would release the guard
            if std::thread::current().id() == thread {
                AUTHORITY.with(|a| *a.borrow_mut() = hold);
            }
            Ok(())
        });
        let accepted = self.clone();
        let branch = PublishHook::branch_metadata(move || accepted.check_branch());
        let check = PublishHook::compose(authority, branch);
        opts.before_publish = Some(match opts.before_publish.take() {
            Some(prior) => PublishHook::compose(prior, check),
            None => check,
        });
        Held
    }
}

/// `POST /{ds}/mappings/{name}/run`: run a stored mapping and commit once.
pub(super) async fn run(
    st: St,
    Path((ds_name, name)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> ApiResult {
    if st.read_only {
        return Err(err(StatusCode::FORBIDDEN, "server is read-only"));
    }
    let ds = dataset(&st, &ds_name)?;
    let params = Params::from_query(&uri);
    super::history::reject_at(&params)?;
    let principal = request.extensions().get::<Principal>().cloned();
    let accepted = Accepted::capture(&st, &ds, principal)?;
    // the grants below are those of the captured branch name
    let principal = accepted.principal.clone();
    let wanted = super::receipt_wanted(&params, &headers);
    let replace = match params.get("mode") {
        None | Some("add") => false,
        Some("replace") => true,
        Some(m) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("mode {m:?}: use add or replace"),
            ));
        }
    };
    let (mut wopts, _cancel_on_drop) =
        super::body_write_options(&st, &params, &headers, principal.as_ref())?;
    wopts.opts.graphs = principal
        .as_ref()
        .and_then(|p| p.view(&ds_name, Endpoint::Upload));
    let restricted = wopts.opts.graphs.is_some();
    let lookup_grants = wopts.opts.graphs.clone();
    wopts.opts.precondition =
        conditional::write_precondition(&headers, ds.store.dataset_id(), &Target::Dataset);
    let dry = wopts
        .opts
        .dry_run
        .as_ref()
        .map(|d| {
            super::dry_run::Request::for_write(
                &st,
                &headers,
                &params,
                d,
                restricted,
                principal.as_ref(),
                &ds,
                &wopts.opts,
            )
        })
        .transpose()?;
    let mut mappings = Mappings::default();
    let mut q = Params(vec![("mapping".into(), name.clone())]);
    if let Some(v) = params.get("version") {
        q.0.push(("mappingVersion".into(), v.to_string()));
    }
    mappings.resolve(&q, &ds)?;
    let (stored_name, version) = mappings.stored.clone().expect("resolved");
    let kind = mappings.kind.expect("resolved");
    let graph = params
        .get("graph")
        .map(|g| oxrdf::NamedNode::new(g).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string())))
        .transpose()?;
    // the graphs replace mode clears: the mapping's constant graphs, or the one graph
    let targets: Option<Vec<Option<oxrdf::NamedNode>>> = if !replace {
        None
    } else if let Some(g) = &graph {
        Some(vec![Some(g.clone())])
    } else {
        match kind {
            MappingKind::Rml | MappingKind::Yarrrml => {
                let m = sparkles::mapping::parse(
                    mappings.mapping.as_deref().unwrap_or_default(),
                    kind,
                    None,
                )?;
                Some(m.constant_graphs().ok_or_else(|| {
                    super::err_code(
                        StatusCode::BAD_REQUEST,
                        "mapping-graphs-unknown",
                        "mode=replace needs constant graph maps, since the graphs a template graph map would clear are not known before the run",
                    )
                })?)
            }
            _ => Some(vec![None]),
        }
    };
    let tmp = tempfile::Builder::new()
        .prefix("sparkles-mapping-")
        .tempdir()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let ct = content_type(&headers);
    let files = if ct == "multipart/form-data" {
        spool_files(request, &st, tmp.path()).await?
    } else if ct.is_empty()
        || headers
            .get(header::CONTENT_LENGTH)
            .is_some_and(|v| v == "0")
    {
        Vec::new()
    } else {
        return Err(err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "send the files the mapping reads as multipart/form-data, or no body",
        ));
    };
    let lookup = super::lookup_param(&params)?;
    let (mut wopts, timeout) = wopts.start();
    let dry = dry.map(|request| request.started(&wopts));
    if wopts.message.is_none() {
        wopts.message = Some(format!("mapping {stored_name} (version {version})").into());
    }
    let grant = sparkles_runtime::server_memory::current_grant();
    let author = wopts.author.as_ref().map(|a| a.to_string());
    let (branch, branch_epoch) = accepted.branch.clone();
    // A run becomes a task when its caller may follow the task, as a reader of the whole
    // branch or as the caller that started it. A preview, and a caller without an
    // identity of its own that reads only some graphs, need the response on this
    // connection.
    let starter = principal
        .as_ref()
        .and_then(|p| task_starter(p, &ds_name, &branch));
    let can_follow = dry.is_none()
        && (starter.is_some()
            || !restricted
                && principal
                    .as_ref()
                    .is_none_or(|p| p.can(&ds_name, Level::Read) && !p.restricted(&ds_name)));
    let scope = BranchScope {
        dataset_id: ds.store.owner_dataset_id(),
        branches: vec![(branch, ds.store.branch_id())],
        branch_epoch: Some(branch_epoch),
        starter,
    };
    let state = st.0.clone();
    let work = move |task: Option<&TaskHandle>| -> ApiResult {
        if let Some(h) = task {
            wopts.cancel = Some(h.cancel_flag());
            let loading = h.clone();
            wopts.load_progress = Some(sparkles::task::LoadObserver::new(move |p| {
                loading.load_progress(p, 0.6, 0.95);
            }));
            h.progress(0.05, "converting mapping sources");
        }
        wopts.check()?;
        // a queued run may start long after its request was authorized
        accepted.check()?;
        let held = accepted.fence(&mut wopts);
        let lookup = match lookup {
            true => Some(super::tabular_lookup(
                &st,
                &ds,
                lookup_grants,
                &wopts,
                grant.as_ref(),
            )?),
            false => None,
        };
        let cx = Ctx {
            st: &st,
            wopts: &wopts,
            grant: grant.as_ref(),
            lookup,
            only_graph: graph.clone(),
            dir: tmp.path(),
        };
        let given = files.clone();
        let mut files = files;
        let reports = tabular::convert(&mut files, &mappings, &params, &cx)?;
        if files.iter().any(|f| given.contains(f)) {
            let extra: Vec<String> = files
                .iter()
                .filter(|f| given.contains(f))
                .map(|f| sparkles::task::display_name(&tabular::client_name(f)))
                .collect();
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "the mapping does not read {}; a run takes only the files its mapping reads",
                    extra.join(", ")
                ),
            ));
        }
        let (rows, quads) = reports.iter().fold((0u64, 0u64), |(r, q), x| {
            (
                r + x["rows"].as_u64().unwrap_or(0),
                q + x["quads"]
                    .as_u64()
                    .or_else(|| x["triples"].as_u64())
                    .unwrap_or(0),
            )
        });
        let warnings: Vec<String> = reports
            .iter()
            .flat_map(|x| x["warnings"].as_array().cloned().unwrap_or_default())
            .filter_map(|w| w.as_str().map(str::to_string))
            .collect();
        let sources = files
            .iter()
            .map(|p| {
                // a mapping's N-Quads already name the graph
                let g = if p.extension().is_some_and(|e| e == "nq") {
                    None
                } else {
                    graph.clone()
                };
                sparkles::io::Source::from_path(p, g).map(|mut s| {
                    s.name = sparkles::task::display_name(&tabular::client_name(p));
                    s.max_decompressed = st.limits.max_decompressed_bytes;
                    s
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(h) = task {
            h.progress(0.6, "loading mapped quads");
        }
        wopts.check()?;
        #[cfg(test)]
        converted_hook(ds.store.owner_dataset_id());
        let kind_commit = sparkles::commit::CommitKind::Load;
        let result = match &targets {
            _ if cx.lookup.is_some() && kind == MappingKind::Template => {
                load_lookup(&ds, &sources, &wopts, replace, graph.as_ref())
            }
            None => ds.store.load_with(&sources, kind_commit, &wopts),
            Some(gs) => ds
                .store
                .replace_with(
                    sparkles::store::ReplaceTarget::Graphs(gs.clone()),
                    &sources,
                    kind_commit,
                    &wopts,
                )
                .map(|(_, r)| r),
        };
        drop(held);
        let receipt = match (result, dry) {
            (Err(Error::DryRun(p)), Some(d)) => {
                accepted.check()?;
                return Ok(d.respond(&ds, &p));
            }
            (r, _) => r.map_err(|e| write_error(accepted.refusal(e), restricted))?,
        };
        drop(tmp);
        let commit = receipt.committed.then_some(receipt.commit.seq);
        if let Some(h) = task {
            h.set_cancellable(false);
            h.progress(0.95, "recording mapping run");
            h.set_detail(json!({
                "mapping": stored_name, "version": version, "commit": commit,
                "rows": rows, "quads": quads,
                "count": if receipt.committed { receipt.commit.inserted } else { 0 },
                "mode": if replace { "replace" } else { "add" },
            }));
        }
        ds.dataset.mappings().record_run(
            &stored_name,
            LastRun {
                time: sparkles::builder::now_rfc3339(),
                version,
                mode: if replace { "replace" } else { "add" }.into(),
                commit,
                quads,
                rows,
                warnings: warnings.clone(),
                author,
            },
        )?;
        let body = json!({
            "mapping": stored_name,
            "version": version,
            "mode": if replace { "replace" } else { "add" },
            "rows": rows,
            "quads": quads,
            "warnings": warnings,
            "reports": reports,
            "count": if receipt.committed { receipt.commit.inserted } else { 0 },
        });
        Ok(
            super::write_report(sparkles_runtime::obs::Op::Upload, quads).attach(write_response(
                &ds,
                StatusCode::OK,
                Some(body),
                &receipt,
                wanted,
                restricted,
            )),
        )
    };
    let result = if can_follow {
        run_or_task(
            &state,
            &ds_name,
            scope,
            work,
            std::time::Duration::from_secs(10),
        )
        .await
    } else {
        blocking(move || work(None)).await
    };
    result.map_err(|e| super::with_timeout(e, timeout))
}

/// The inputs here are exclusively the server's own N-Triples spools of a
/// CONSTRUCT with a lookup. Never interpret a client RDF label as a store id.
fn load_lookup(
    ds: &Dataset,
    sources: &[sparkles::io::Source],
    options: &WriteOptions,
    replace: bool,
    graph: Option<&oxrdf::NamedNode>,
) -> sparkles::Result<sparkles::commit::Receipt> {
    ds.store.load_graph_with_blank_nodes(
        sources,
        options,
        replace,
        graph,
        sparkles::tabular::template::lookup_id,
    )
}

/// `p` as the starter of a mapping task on `branch` of `ds`, with a key of all it may
/// read and write there through uploads. `None` for a caller without an identity of its
/// own, since anonymous callers cannot be told apart, and without the access a run needs.
fn task_starter(p: &Principal, ds: &str, branch: &str) -> Option<TaskStarter> {
    let identity = p.identity()?.to_string();
    let ds = on_branch(ds, branch);
    p.can_at(&ds, Endpoint::Upload, Level::Write)
        .then(|| TaskStarter {
            identity,
            access: format!("{:?}", p.view(&ds, Endpoint::Upload)),
        })
}

/// Whether `p` started the mapping task `t` and still has the access it started it with.
/// The caller checks that the task's branch is the same incarnation.
pub(super) fn started_task(p: &Principal, t: &Task) -> bool {
    let (Some(starter), [(branch, _)]) = (&t.starter, t.branches.as_slice()) else {
        return false;
    };
    t.kind == TASK && task_starter(p, &t.dataset, branch).as_ref() == Some(starter)
}

/// Disconnects cancel a queued or running operation until the client has
/// received ownership of its task. Never resubmit a write on the timeout path.
struct Pending<'a> {
    state: &'a AppState,
    id: Option<String>,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            self.state.cancel_task(id);
        }
    }
}

async fn run_or_task(
    state: &std::sync::Arc<AppState>,
    name: &str,
    scope: BranchScope,
    work: impl FnOnce(Option<&TaskHandle>) -> ApiResult + Send + 'static,
    wait: std::time::Duration,
) -> ApiResult {
    super::task_start_check(state, None, name)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let held = sparkles_runtime::ratelimit::hold();
    let task = state.start_task_scoped(state.next_task_id(), TASK, name, scope, move |handle| {
        let _held = held;
        let result = work(Some(handle));
        // The original HTTP error belongs to the requesting caller only.
        // Task messages must not include uploaded data or connection errors.
        let status = match &result {
            Ok(_) => Ok("mapping run complete".to_owned()),
            Err(_) if handle.is_cancelled() => Err(Error::Cancelled.into()),
            Err(e) => Err(sparkles_runtime::state::TaskFailure::error(format!(
                "mapping run failed (HTTP {})",
                e.0
            ))),
        };
        let _ = tx.send(result);
        status
    });
    if !task.active() {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "mapping task admission closed",
        ));
    }
    let mut pending = Pending {
        state,
        id: Some(task.id.clone()),
    };
    let response = tokio::time::timeout(wait, rx).await;
    pending.id = None;
    match response {
        Ok(Ok(result)) => result,
        Ok(Err(_)) if task.cancel.load(std::sync::atomic::Ordering::Relaxed) => {
            Err(Error::Cancelled.into())
        }
        Ok(Err(_)) => Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "mapping worker stopped",
        )),
        Err(_) => {
            // A task can leave the queue or reach another phase while the
            // caller waits. Return its current state and progress.
            let snapshot = state
                .tasks
                .lock()
                .iter()
                .find(|current| current.id == task.id)
                .cloned()
                .unwrap_or(task);
            Ok((StatusCode::ACCEPTED, Json(snapshot)).into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::commit::CommitKind;
    use sparkles::io::Source;
    use sparkles::store::{Store, StoreOptions};
    use sparkles_runtime::auth::{Access, Grants, Kind, Restricted, Scheme};
    use sparkles_runtime::state::DbType;

    #[test]
    fn a_task_starter_has_an_identity_and_its_access() {
        let caller = |kind, name: &str, level, graph: &str| {
            let grant = Restricted {
                dataset: "ds".into(),
                level,
                endpoints: None,
                graphs: Some(vec![graph.into()]),
                branches: None,
                lifts: Vec::new(),
                server_models: false,
                views: Vec::new(),
            };
            let access = Access::of(Grants {
                restricted: vec![grant],
                ..Default::default()
            });
            Principal::new(kind, name, Scheme::Basic, access)
        };
        let starter = |p: &Principal| task_starter(p, "ds", "main");
        let ann = caller(Kind::User, "ann", Level::Write, "urn:g");
        assert!(starter(&ann).is_some());
        assert_eq!(starter(&ann), starter(&ann.clone()));
        for other in [
            caller(Kind::User, "ben", Level::Write, "urn:g"),
            caller(Kind::Token, "ann", Level::Write, "urn:g"),
            caller(Kind::User, "ann", Level::Write, "urn:h"),
        ] {
            assert!(starter(&other).is_some());
            assert_ne!(starter(&ann), starter(&other), "{other:?}");
        }
        for none in [
            Principal::local(),
            caller(Kind::Anonymous, "", Level::Write, "urn:g"),
            caller(Kind::User, "ann", Level::Read, "urn:g"),
        ] {
            assert_eq!(starter(&none), None, "{none:?}");
        }
    }

    /// A state with the dataset `ds` and its branch `dev`, and one quad to load there.
    fn branch_state(dir: &std::path::Path) -> (AppState, Arc<Dataset>, Source) {
        let state = AppState::new(
            dir,
            StoreOptions::default(),
            std::time::Duration::from_secs(30),
        )
        .unwrap();
        let ds = state.attach("ds", DbType::Persistent, None).unwrap();
        ds.store.create_branch("dev", &Default::default()).unwrap();
        let quad = b"<urn:s> <urn:p> <urn:o> .\n".to_vec();
        let source = Source::from_bytes(quad, oxrdfio::RdfFormat::NTriples, None);
        (state, ds, source)
    }

    #[test]
    fn a_rename_before_publication_refuses_the_commit() {
        for back in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (state, ds, source) = branch_state(dir.path());
            let dev = state.branch_dataset(&ds, "dev").unwrap();
            let accepted = Accepted {
                st: Arc::new(state),
                ds: dev.clone(),
                principal: None,
                branch: dev.store.branch_identity().unwrap(),
            };
            accepted.check().unwrap();
            let mut opts = WriteOptions::default();
            let _held = accepted.fence(&mut opts);
            // the run passed its first check before the rename
            ds.store.rename_branch("dev", "away").unwrap();
            if back {
                ds.store.rename_branch("away", "dev").unwrap();
            }
            let e = dev
                .store
                .load_with(&[source], CommitKind::Load, &opts)
                .unwrap_err();
            assert!(matches!(e, Error::PreconditionFailed(_)), "{back}: {e}");
            assert_eq!(dev.store.snapshot().len(), 0, "{back}");
            assert!(accepted.check().is_err(), "{back}");
        }
    }

    #[cfg(feature = "auth")]
    #[test]
    fn a_commit_holds_the_callers_authority_and_refuses_a_changed_one() {
        let dir = tempfile::tempdir().unwrap();
        let (mut state, ds, source) = branch_state(dir.path());
        let config = dir.path().join("auth.toml");
        std::fs::write(&config, "version = 1").unwrap();
        let (auth, _) = sparkles_runtime::auth::Auth::open(&config, dir.path()).unwrap();
        let auth = Arc::new(auth);
        state.auth = Some(auth.clone());
        let ann = Principal::new(
            Kind::User,
            "ann",
            Scheme::Basic,
            Access::of(Grants::default()),
        )
        .with_guard(state.graphrag_guard.clone(), auth.epoch());
        let accepted = Accepted {
            st: Arc::new(state),
            ds: ds.clone(),
            principal: Some(ann),
            branch: ds.store.branch_identity().unwrap(),
        };
        let kept = || AUTHORITY.with(|a| a.borrow().is_some());
        let mut opts = WriteOptions::default();
        let held = accepted.fence(&mut opts);
        ds.store
            .load_with(std::slice::from_ref(&source), CommitKind::Load, &opts)
            .unwrap();
        assert!(kept());
        drop(held);
        assert!(!kept());
        // this returns only because the commit's guard is released
        drop(auth.authority_registry().begin_update());
        let mut opts = WriteOptions::default();
        let _held = accepted.fence(&mut opts);
        let other = b"<urn:s2> <urn:p> <urn:o> .\n".to_vec();
        let other = Source::from_bytes(other, oxrdfio::RdfFormat::NTriples, None);
        let e = ds
            .store
            .load_with(&[other], CommitKind::Load, &opts)
            .unwrap_err();
        assert!(
            matches!(&e, Error::Managed(m) if m.kind == ManagedErrorKind::AuthorityChanged),
            "{e}"
        );
        assert!(!kept());
        assert_eq!(ds.store.snapshot().len(), 1);
    }

    #[test]
    fn failed_lookup_load_rolls_back_terms_blank_ids_and_graph() {
        let dir = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(
            AppState::new(
                dir.path(),
                StoreOptions::default(),
                std::time::Duration::from_secs(30),
            )
            .unwrap(),
        );
        let ds = state.attach("ds", DbType::Persistent, None).unwrap();
        let source = |nt: &str| {
            Source::from_bytes(nt.as_bytes().to_vec(), oxrdfio::RdfFormat::NTriples, None)
        };
        ds.store
            .load(&[source("<urn:before> <urn:p> <urn:o> .\n")])
            .unwrap();
        let before = ds.store.head_commit();
        let predicate =
            oxrdf::Term::NamedNode(oxrdf::NamedNode::new("urn:lookup-only-predicate").unwrap());
        let next_id = || {
            let mut txn = ds
                .store
                .try_write_with(CommitKind::Load, Default::default())
                .unwrap();
            assert!(
                txn.lookup_key(&sparkles::id::term_key(&predicate))
                    .is_none()
            );
            let id = txn.new_bnode();
            txn.discard_terms().unwrap();
            id
        };
        let next = next_id();
        for replace in [false, true] {
            let good = source("_:fresh <urn:lookup-only-predicate> <urn:new-object> .\n");
            // A parse error in the second file comes after the first one's
            // predicate and blank node have been encoded.
            let bad = source("not N-Triples");
            assert!(load_lookup(&ds, &[good, bad], &Default::default(), replace, None).is_err());
            assert_eq!(ds.store.head_commit().seq, before.seq);
            assert_eq!(ds.store.snapshot().len(), 1);
            assert_eq!(ds.store.snapshot().lookup_term(&predicate), None);
            assert_eq!(next_id(), next);

            let cancel = WriteOptions {
                before_publish: Some(PublishHook::new(|| Err(Error::Cancelled))),
                ..Default::default()
            };
            let good = source("_:fresh <urn:lookup-only-predicate> <urn:new-object> .\n");
            assert!(matches!(
                load_lookup(&ds, &[good], &cancel, replace, None),
                Err(Error::Cancelled)
            ));
            assert_eq!(ds.store.head_commit().seq, before.seq);
            assert_eq!(ds.store.snapshot().len(), 1);
            assert_eq!(next_id(), next);
        }
    }

    #[test]
    fn lookup_load_admits_memory_before_encoding_and_reports_preview_refusal() {
        let store = Store::in_memory(StoreOptions {
            max_memory_bytes: Some(1),
            ..Default::default()
        });
        let sources = [Source::from_bytes(
            b"_:fresh <urn:p> <urn:o> .\n".to_vec(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )];
        for replace in [false, true] {
            let result = store.load_graph_with_blank_nodes(
                &sources,
                &Default::default(),
                replace,
                None,
                |_| panic!("encoded before admission"),
            );
            assert!(matches!(result, Err(Error::StorageFull(_))));
            let preview = WriteOptions {
                dry_run: Some(Default::default()),
                ..Default::default()
            };
            let result =
                store.load_graph_with_blank_nodes(&sources, &preview, replace, None, |_| None);
            assert!(matches!(result, Err(Error::DryRun(p)) if p.storage.refused.is_some()));
            assert_eq!(store.snapshot().len(), 0);
        }
    }

    #[test]
    fn lookup_bulk_add_preserves_old_rows_and_replace_removes_them() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                bulk_threshold: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let source = |nt: &str| {
            Source::from_bytes(nt.as_bytes().to_vec(), oxrdfio::RdfFormat::NTriples, None)
        };
        store
            .load(&[source("<urn:old> <urn:p> <urn:o> .\n")])
            .unwrap();
        let sources = [source(&"<urn:new> <urn:p> <urn:o> .\n".repeat(5))];
        let options = WriteOptions::default();
        assert!(store.load_rebuilds(&sources, &options).unwrap());
        for (replace, size) in [(false, 2), (true, 1)] {
            let before = store.snapshot();
            let preview = WriteOptions {
                dry_run: Some(Default::default()),
                ..Default::default()
            };
            let result =
                store.load_graph_with_blank_nodes(&sources, &preview, replace, None, |_| None);
            assert!(matches!(result, Err(Error::DryRun(_))));
            assert_eq!(store.snapshot().commit, before.commit);
            store
                .load_graph_with_blank_nodes(&sources, &options, replace, None, |_| None)
                .unwrap();
            let after = store.snapshot();
            assert_eq!(after.len(), size);
            assert!(!std::sync::Arc::ptr_eq(
                &before.generation,
                &after.generation
            ));
        }
        drop(store);
        assert_eq!(
            Store::open(dir.path(), Default::default())
                .unwrap()
                .snapshot()
                .len(),
            1
        );
    }
}
