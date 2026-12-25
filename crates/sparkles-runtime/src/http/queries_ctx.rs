//! Shared stored-query request target helpers used by auth admission and HTTP handlers.

use super::{ApiResult, Params, err};
use crate::auth::Principal;
use crate::state::{AppState, Dataset, Lookup};
use axum::http::{HeaderMap, StatusCode, Uri};

/// The version of the stored query a run used.
pub const SPARKLES_QUERY_VERSION: &str = "sparkles-query-version";

/// The owner whose private query a run names. Only an admin names another owner, and
/// the management routes take `?owner=` instead.
pub const SPARKLES_QUERY_OWNER: &str = "sparkles-query-owner";

/// The version in the URI of a stored run and the owner its `Sparkles-Query-Owner` header
/// names, which the auth layer resolves at admission as the run does. A version that
/// does not parse is left to the run to refuse.
pub fn run_target(uri: &Uri, headers: &HeaderMap) -> (Option<u64>, Option<String>) {
    let version = version_param(&Params::from_query(uri)).ok().flatten();
    (version, owner_header(headers))
}

/// The definition that a run of `name` on `ds` uses, as `p` sees it. The catalog of the
/// request's branch comes first. A branch without a definition of the name runs the
/// stored update of `main`, so that an update staged for review needs no copy of its
/// definition on every review branch. A stored query stays with its branch.
pub fn resolve_run(
    st: &AppState,
    ds: &Dataset,
    p: &Principal,
    name: &str,
    version: Option<u64>,
    owner: Option<&str>,
) -> Option<sparkles::stored::Stored> {
    let v = p.viewer(&ds.name, owner);
    let own = ds.dataset.queries();
    if let Some(s) = own.get_visible(name, version, v) {
        return Some(s);
    }
    if ds.branch_name() == sparkles::branch::MAIN || own.get_visible(name, None, v).is_some() {
        return None;
    }
    let Lookup::Open(main) = st.lookup(&ds.name) else {
        return None;
    };
    main.dataset
        .queries()
        .get_visible(name, version, v)
        .filter(|s| s.definition.kind == sparkles::stored::DefKind::Update)
}

/// The owner a `Sparkles-Query-Owner` header names, trimmed, or `None` when it is absent
/// or blank.
pub fn owner_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SPARKLES_QUERY_OWNER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|o| !o.is_empty())
        .map(str::to_string)
}

pub fn version_param(params: &Params) -> ApiResult<Option<u64>> {
    params
        .get("version")
        .map(|v| {
            v.trim_start_matches('v')
                .parse::<u64>()
                .map_err(|_| err(StatusCode::BAD_REQUEST, "version must be a version number"))
        })
        .transpose()
}

/// The audit record of one run of a governed stored update. The surface that runs the
/// update opens it as soon as the definition is resolved, so that a refusal by a grant, a
/// pin or the review policy is recorded like one by a precondition. Every way out writes
/// one record, and one that is dropped without an outcome, as when the client
/// disconnects, is `abandoned`. A record never holds a parameter value.
pub struct StoredUpdateAudit {
    principal: String,
    dataset: String,
    branch: String,
    query: String,
    version: u64,
    digest: String,
    done: bool,
}

impl StoredUpdateAudit {
    /// The record of a run of `stored`, or `None` when the definition has no policy or
    /// when the run is a preview, which changes nothing.
    pub fn open(
        p: &Principal,
        dataset: &str,
        branch: &str,
        query: &str,
        stored: &sparkles::stored::Stored,
        preview: bool,
    ) -> Option<StoredUpdateAudit> {
        (stored.definition.is_governed() && !preview).then(|| StoredUpdateAudit {
            principal: p.id(),
            dataset: dataset.to_string(),
            branch: branch.to_string(),
            query: query.to_string(),
            version: stored.version.version,
            digest: stored.version.digest.clone(),
            done: false,
        })
    }

    /// Name the branch that the run writes when a review policy moved it to another one.
    pub fn redirect(&mut self, branch: &str) {
        self.branch = branch.to_string();
    }

    /// The update ran, and `commit` holds its changes if there were any.
    pub fn completed(mut self, status: u16, commit: Option<u64>) {
        self.write("completed", status, None, commit);
    }

    /// The run was refused or failed with the error `code`, and nothing was written.
    pub fn refused(mut self, status: u16, code: &str) {
        self.write("refused", status, Some(code), None);
    }

    fn write(&mut self, result: &str, status: u16, code: Option<&str>, commit: Option<u64>) {
        self.done = true;
        tracing::info!(
            target: "sparkles::audit",
            event = "stored_update",
            principal = %self.principal,
            dataset = %self.dataset,
            branch = %self.branch,
            query = %self.query,
            version = self.version,
            digest = %self.digest,
            result,
            status,
            code,
            commit,
            "a governed stored update ran"
        );
    }
}

impl Drop for StoredUpdateAudit {
    fn drop(&mut self) {
        if !self.done {
            self.write("abandoned", 499, None, None);
        }
    }
}
