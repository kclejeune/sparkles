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
/// the head, before the dataset serves a write. The first caller of an opening does this,
/// and the others wait for it. It can evaluate the views' queries, so it runs in a thread
/// that opens a dataset or a branch and never under the routing lock.
pub fn prepare(st: &AppState, name: &str, ds: &sparkles::Dataset) {
    if ds.inner_state().views.has_commit_views() {
        ds.prepare_views_once(|| {
            #[cfg(any(test, feature = "failpoints"))]
            st.lifecycle_hooks
                .run(crate::state::tests::HookPoint::PreparingViews, name);
            start(st, name, ds);
        });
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
    use crate::state::tests::HookPoint;
    use sparkles::catalog::DatasetKind;
    use sparkles::incr::{Maintenance, OnFailure, ViewDef, ViewState};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(20);

    fn data(from: usize, n: usize) -> String {
        let rows: String = (from..from + n)
            .map(|i| format!("<urn:s{i}> <urn:v> \"value {i}\" . "))
            .collect();
        format!("INSERT DATA {{ {rows} }}")
    }

    /// Give `ds` five rows and a view that refuses a write over its budget, on `main` and
    /// `dev`.
    fn guard(ds: &sparkles::Dataset) {
        ds.update(&data(0, 5)).unwrap();
        let def = ViewDef {
            maintenance: Maintenance::Commit,
            on_failure: Some(OnFailure::Reject),
            memory_bytes: 1 << 20,
            branches: vec!["main".into(), "dev".into()],
            ..ViewDef::table("SELECT ?s ?v WHERE { ?s <urn:v> ?v }")
        };
        ds.views().put("guard", def).unwrap();
    }

    fn refuses(ds: &crate::state::Dataset) {
        let refused = ds.dataset.update(&data(100, 20_000)).unwrap_err();
        assert_eq!(refused.code(), "view-maintenance", "{refused}");
    }

    /// Pause the first preparation of the views of `ds`. The receiver tells of it, and the
    /// sender ends the pause.
    fn pause(st: &AppState) -> (Receiver<()>, Sender<()>) {
        let (entered_tx, entered) = channel();
        let (release, release_rx) = channel::<()>();
        st.lifecycle_hooks
            .set(HookPoint::PreparingViews, "ds", move || {
                entered_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(WAIT);
            });
        (entered, release)
    }

    /// A dataset that the server attaches, and a branch it opens, enforce their persisted
    /// views from the first write on.
    #[test]
    fn a_served_dataset_enforces_its_views_at_once() {
        let dir = tempfile::tempdir().unwrap();
        {
            let ds = sparkles::Dataset::open(dir.path()).unwrap();
            guard(&ds);
            ds.create_branch("dev", &Default::default()).unwrap();
        }
        let st = AppState::standalone(Default::default(), Duration::from_secs(30));
        let main = st
            .attach("ds", DatasetKind::Persistent, Some(dir.path()))
            .unwrap();
        let dev = st.branch_dataset(&main, "dev").unwrap();
        for ds in [&main, &dev] {
            refuses(ds);
            ds.dataset.update(&data(50, 1)).unwrap();
            let view = ds.dataset.views().get("guard").unwrap();
            assert_eq!((view.state, view.rows), (ViewState::Current, 6));
        }
    }

    /// A state that opens its registered datasets at construction hands each out with its
    /// views prepared. A lookup beside the first one waits for the same preparation and
    /// does not install a host of its own meanwhile.
    #[test]
    fn a_synchronously_opened_dataset_enforces_its_views_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let timeout = Duration::from_secs(30);
        {
            let st = AppState::new(dir.path(), Default::default(), timeout).unwrap();
            guard(&st.create("ds", DatasetKind::Persistent).unwrap().dataset);
        }
        type Open = fn(&std::path::Path, Duration) -> AppState;
        let constructors: [Open; 2] = [
            |dir, timeout| AppState::new(dir, Default::default(), timeout).unwrap(),
            |dir, timeout| {
                AppState::builder(dir, Default::default(), timeout)
                    .build()
                    .unwrap()
            },
        ];
        for open in constructors {
            let st = open(dir.path(), timeout);
            let (entered, release) = pause(&st);
            std::thread::scope(|scope| {
                let first = scope.spawn(|| st.get("ds").unwrap());
                entered
                    .recv_timeout(WAIT)
                    .expect("the first lookup prepares the views");
                let (second_entered, second_release) = pause(&st);
                let (found_tx, found) = channel();
                let state = &st;
                let second = scope.spawn(move || found_tx.send(state.get("ds").unwrap()).unwrap());
                let early = found.recv_timeout(Duration::from_millis(200));
                let prepared_twice = second_entered.try_recv().is_ok();
                release.send(()).unwrap();
                second_release.send(()).unwrap();
                assert!(early.is_err(), "a lookup did not wait for the views");
                assert!(
                    !prepared_twice,
                    "a lookup prepared the views beside the first"
                );
                refuses(&found.recv_timeout(WAIT).unwrap());
                refuses(&first.join().unwrap());
                second.join().unwrap();
                assert!(second_entered.try_recv().is_err());
            });
        }
    }

    type Attach = fn(&AppState, &std::path::Path) -> anyhow::Result<Arc<crate::state::Dataset>>;

    /// The ways to attach the directory of a dataset as `ds`.
    const ATTACH: [Attach; 3] = [
        |st, dir| st.attach("ds", DatasetKind::Persistent, Some(dir)),
        |st, dir| st.attach_existing("ds", dir),
        |st, dir| {
            st.catalog.expect("ds")?;
            st.attach_expected("ds", DatasetKind::Persistent, Some(dir))
        },
    ];

    /// No lookup finds an attachment before its views are prepared.
    #[test]
    fn an_attachment_is_published_with_its_views() {
        for attach in ATTACH {
            let dir = tempfile::tempdir().unwrap();
            guard(&sparkles::Dataset::open(dir.path()).unwrap());
            let st = AppState::standalone(Default::default(), Duration::from_secs(30));
            let (entered, release) = pause(&st);
            std::thread::scope(|scope| {
                let attached = scope.spawn(|| attach(&st, dir.path()).unwrap());
                entered.recv_timeout(WAIT).unwrap();
                let early = st.catalog.get("ds").is_some() || st.get("ds").is_some();
                release.send(()).unwrap();
                assert!(!early, "the attachment was published before its views");
                refuses(&attached.join().unwrap());
            });
        }
    }

    /// Memory that an attach returns can call a waiter of the pool back on the same thread.
    /// A callback that deletes the attachment runs once the attach has its result.
    #[test]
    fn a_pool_waiter_can_delete_the_dataset_that_is_attached() {
        for attach in ATTACH {
            let dir = tempfile::tempdir().unwrap();
            drop(sparkles::Dataset::open(dir.path()).unwrap());
            let data_dir = tempfile::tempdir().unwrap();
            let st = AppState::with_memory(
                data_dir.path(),
                Default::default(),
                Duration::from_secs(30),
                Some(128 << 20),
            )
            .unwrap();
            let st = Arc::new(st);
            let pool = st.catalog.pool().unwrap().clone();
            // the waiter needs more than is free, and the return of the grant wakes it
            let grant = pool.try_grant(pool.capacity() / 2).unwrap();
            let (deleted_tx, deleted) = channel();
            let state = st.clone();
            let ticket = pool.enter(
                pool.capacity() / 4 * 3,
                Some(Arc::new(move || {
                    let _ = deleted_tx.send(state.catalog.delete("ds").unwrap());
                })),
            );
            st.lifecycle_hooks
                .set(HookPoint::AttachmentPublished, "ds", move || drop(grant));
            let attached = attach(&st, dir.path()).unwrap();
            assert!(deleted.try_recv().unwrap(), "the callback deleted it");
            assert!(st.catalog.get("ds").is_none());
            attached.dataset.update(&data(0, 1)).unwrap();
            drop(ticket);
        }
    }

    /// An attachment that is deleted before it is routed is a conflict, also when its name
    /// was used again, and the replacement stays.
    #[test]
    fn an_attachment_that_is_gone_before_its_routing_is_a_conflict() {
        for attach in ATTACH {
            for replaced in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                drop(sparkles::Dataset::open(dir.path()).unwrap());
                let st = Arc::new(AppState::standalone(
                    Default::default(),
                    Duration::from_secs(30),
                ));
                let state = st.clone();
                st.lifecycle_hooks
                    .set(HookPoint::AttachmentPublished, "ds", move || {
                        assert!(state.catalog.delete("ds").unwrap());
                        if replaced {
                            let memory = sparkles::catalog::Attach::Memory;
                            state.catalog.attach("ds", memory).unwrap();
                        }
                    });
                let Err(e) = attach(&st, dir.path()) else {
                    panic!("the attachment is gone (replaced: {replaced})");
                };
                let e = e.downcast_ref::<sparkles::Error>().unwrap();
                assert_eq!(e.code(), "conflict", "{e}");
                assert_eq!(st.get("ds").is_some(), replaced);
            }
        }
    }
}
