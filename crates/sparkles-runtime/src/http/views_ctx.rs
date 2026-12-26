//! Incremental views runtime host startup, error status mapping, and audit logging.

use crate::auth::Principal;
use crate::state::AppState;
use axum::http::StatusCode;
use sparkles::access::GraphAccess;
use sparkles::incr::Host;
use std::sync::Arc;

/// The status of an error of the views by its code.
pub fn status(code: &str) -> StatusCode {
    match code {
        "view-not-found" => StatusCode::NOT_FOUND,
        "invalid-view" | "unsupported-option" | "not-incremental" | "commit-maintenance" => {
            StatusCode::BAD_REQUEST
        }
        "view-access" | "forbidden" | "declassify-required" => StatusCode::FORBIDDEN,
        "view-graph" => StatusCode::CONFLICT,
        // a write that a view maintained at commit with `onFailure: reject` refused
        "view-maintenance" => StatusCode::CONFLICT,
        "view-behind" | "view-ahead" | "view-suspended" | "views-unavailable" | "pass-timeout" => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        "too-many-live-queries" => StatusCode::TOO_MANY_REQUESTS,
        "over-budget" => StatusCode::INSUFFICIENT_STORAGE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// How the server resolves a view's principal: a configured user's view of the
/// dataset through the query endpoint, refused unless the user may query it.
struct ServerHost {
    #[cfg(feature = "auth")]
    auth: Option<Arc<crate::auth::Auth>>,
    #[cfg(feature = "auth")]
    dataset: String,
    state: sparkles::dataset::StateReference,
}

impl Host for ServerHost {
    fn access(&self, principal: Option<&str>) -> sparkles::Result<Option<Arc<GraphAccess>>> {
        #[cfg(feature = "auth")]
        if let (Some(a), Some(name)) = (&self.auth, principal) {
            let p = a.user_principal(name).ok_or_else(|| {
                sparkles::incr::error(
                    "invalid-view",
                    format!("the view principal {name} is not a user of the access policy"),
                )
            })?;
            let state = self
                .state
                .upgrade()
                .ok_or_else(|| sparkles::Error::invalid("dataset closed"))?;
            let branch = state.store.branch_name();
            let p = p.on_branch((branch != sparkles::branch::MAIN).then_some(branch.as_str()));
            if !p.can_at(
                &self.dataset,
                crate::auth::Endpoint::Query,
                crate::auth::Level::Read,
            ) {
                return Err(sparkles::incr::error(
                    "invalid-view",
                    format!("the view principal {name} may not query /{}", self.dataset),
                ));
            }
            return Ok(p.view(&self.dataset, crate::auth::Endpoint::Query));
        }
        let _ = principal;
        Ok(None)
    }

    fn restricts_reads(&self) -> bool {
        #[cfg(feature = "auth")]
        if let Some(a) = &self.auth {
            return a.policy().restricts_reads(&self.dataset);
        }
        false
    }

    fn prefixes(&self) -> Vec<(String, String)> {
        self.state
            .upgrade()
            .map(|s| s.store.prefixes().into_iter().collect())
            .unwrap_or_default()
    }

    fn inference(&self) -> Option<sparkles::incr::Inference> {
        sparkles::handles::views::inference(&*self.state.upgrade()?)
    }

    fn aggregate_errors(&self) -> sparkles::sparql::AggregateErrors {
        self.state
            .upgrade()
            .map(|s| s.store.aggregate_errors())
            .unwrap_or_default()
    }

    fn stored_query(&self, name: &str) -> sparkles::Result<String> {
        let s = self
            .state
            .upgrade()
            .ok_or_else(|| sparkles::Error::invalid("the dataset is closed"))?;
        s.queries
            .get(name, None)
            .map(|q| q.definition.query)
            .ok_or_else(|| {
                sparkles::incr::error("invalid-view", format!("no stored query {name:?}"))
            })
    }

    fn epoch(&self) -> u64 {
        #[cfg(feature = "auth")]
        if let Some(a) = &self.auth {
            return a.epoch();
        }
        0
    }

    fn view_access(&self, event: &sparkles::incr::ViewAccessEvent<'_>) {
        #[cfg(feature = "auth")]
        let dataset = Some(self.dataset.as_str());
        #[cfg(not(feature = "auth"))]
        let dataset = None;
        event.log(dataset);
    }
}

/// Start the views of a dataset the server opens, with the server's principals.
pub fn start(st: &AppState, name: &str, ds: &sparkles::Dataset) {
    #[cfg(not(feature = "auth"))]
    let _ = name;
    // the marks of the dataset's view graphs are its main store's, which its branches share
    #[cfg(feature = "auth")]
    if let Some(a) = &st.auth
        && !ds.store().is_branch()
    {
        a.view_marks().register(name, ds.state_reference());
    }
    ds.inner_state().views.set_options(st.views_options.clone());
    ds.start_views(Arc::new(ServerHost {
        #[cfg(feature = "auth")]
        auth: st.auth.clone(),
        #[cfg(feature = "auth")]
        dataset: name.to_string(),
        state: ds.state_reference(),
    }));
}

/// Record in the audit log that `p` released the output of view `view`, whose definition
/// is `def`, to whoever reads its graph (spec F13 §6.1). A definition that does not
/// declassify records nothing.
pub fn declassified(ds: &str, view: &str, def: &sparkles::incr::ViewDef, p: &Principal) {
    let Some(graph) = def.output_graph(view).filter(|_| def.declassifies()) else {
        return;
    };
    tracing::info!(
        target: "sparkles::audit",
        event = "view_declassified",
        dataset = ds,
        view = view,
        query = def.query.as_deref(),
        stored_query = def.stored_query.as_deref(),
        graph = graph.as_str(),
        principal = p.id().as_str(),
    );
}

/// [`start`] the views of a dataset with views maintained at commit and bring those to
/// the head, before the dataset serves a write. It can evaluate the views' queries, so it
/// runs in a thread that opens a dataset or a branch and never under the routing lock.
pub fn prepare(st: &AppState, name: &str, ds: &sparkles::Dataset) {
    if ds.inner_state().views.has_commit_views() {
        start(st, name, ds);
        ds.prepare_views();
    }
}

/// Record a refused view management request (`PUT`, `DELETE` or `POST .../rebuild`) of
/// a caller who sees dataset `ds`, as `view_access` with `op = "manage"` in the audit
/// log. `reason` is `level` when the caller's grants do not reach the route's level
/// and `read-only` when the server refuses every change.
pub fn manage_refused(ds: &str, view: &str, p: &Principal, reason: &str) {
    tracing::info!(
        target: "sparkles::audit",
        event = "view_access",
        dataset = ds,
        view = view,
        op = "manage",
        decision = "deny",
        reason = reason,
        cached = false,
        principal = p.id().as_str(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::catalog::DatasetKind;
    use sparkles::incr::{Maintenance, OnFailure, ViewDef, ViewState};
    use std::time::Duration;

    /// A dataset that the server attaches, and a branch it opens, enforce their persisted
    /// views from the first write on.
    #[test]
    fn a_served_dataset_enforces_its_views_at_once() {
        let data = |from: usize, n: usize| {
            let rows: String = (from..from + n)
                .map(|i| format!("<urn:s{i}> <urn:v> \"value {i}\" . "))
                .collect();
            format!("INSERT DATA {{ {rows} }}")
        };
        let dir = tempfile::tempdir().unwrap();
        {
            let ds = sparkles::Dataset::open(dir.path()).unwrap();
            ds.update(&data(0, 5)).unwrap();
            ds.create_branch("dev", &Default::default()).unwrap();
            let def = ViewDef {
                maintenance: Maintenance::Commit,
                on_failure: Some(OnFailure::Reject),
                memory_bytes: 1 << 20,
                branches: vec!["main".into(), "dev".into()],
                ..ViewDef::table("SELECT ?s ?v WHERE { ?s <urn:v> ?v }")
            };
            ds.views().put("guard", def).unwrap();
        }
        let st = AppState::standalone(Default::default(), Duration::from_secs(30));
        let main = st
            .attach("ds", DatasetKind::Persistent, Some(dir.path()))
            .unwrap();
        let dev = st.branch_dataset(&main, "dev").unwrap();
        for ds in [&main, &dev] {
            let refused = ds.dataset.update(&data(100, 20_000)).unwrap_err();
            assert_eq!(refused.code(), "view-maintenance", "{refused}");
            ds.dataset.update(&data(50, 1)).unwrap();
            let view = ds.dataset.views().get("guard").unwrap();
            assert_eq!((view.state, view.rows), (ViewState::Current, 6));
        }
    }
}
