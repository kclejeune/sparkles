//! Incremental views and live queries (spec F13): `table` views kept current after
//! every commit, read with `SERVICE view:read`, and queries whose result changes reach
//! a subscriber as diffs.
//!
//! ```
//! use sparkles::Dataset;
//! use sparkles::incr::{LiveEvent, LiveOptions, ViewDef};
//!
//! let ds = Dataset::memory();
//! ds.update("INSERT DATA { <urn:a> <urn:in> <urn:t> . <urn:b> <urn:in> <urn:t> }")?;
//! let q = "SELECT ?t (COUNT(?p) AS ?n) WHERE { ?p <urn:in> ?t } GROUP BY ?t";
//! ds.views().put("sizes", ViewDef::table(q))?;
//! ds.views().wait_built("sizes", std::time::Duration::from_secs(10))?;
//! let rows = ds.views().read("sizes")?;
//! assert_eq!(rows.rows.len(), 1);
//!
//! let live = ds.live(q, &LiveOptions::default())?;
//! assert!(matches!(live.next(), Some(LiveEvent::Snapshot { .. })));
//! ds.update("INSERT DATA { <urn:c> <urn:in> <urn:t> }")?;
//! let diff = live.next_timeout(std::time::Duration::from_secs(10));
//! assert!(matches!(diff, Some(LiveEvent::Diff { .. })));
//! # Ok::<_, sparkles::Error>(())
//! ```

use crate::Dataset;
use crate::access::GraphAccess;
use crate::dataset::{DatasetState, StoreHandle};
use crate::error::{Error, Result};
use crate::incr::{Host, Inference, Kind, LiveOptions, LiveQuery, PlanNode, ViewDef, ViewInfo};
use crate::sparql::viewsvc::{OpenedView, ViewOpen, ViewRead, ViewRows, ViewSource};
use std::sync::Arc;
#[cfg(test)]
use std::sync::Weak;
use std::time::Duration;

/// The dataset's views (from [`Dataset::views`]).
#[derive(Clone)]
pub struct Views {
    pub(crate) ds: Dataset,
}

/// A graph that a `graph` view writes or wrote (from [`Views::graphs`]).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewGraphInfo {
    /// the graph's IRI
    pub graph: String,
    /// the view that writes it, absent once that view is gone
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// whether a view without `declassify` wrote it, and nobody declassified it since
    pub undeclassified: bool,
}

/// What the embedded library tells the runtime: every principal reads every quad,
/// the dataset's prefixes apply and stored queries resolve from its catalog.
struct LibraryHost {
    state: crate::dataset::StateReference,
}

impl Host for LibraryHost {
    fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
        Ok(None)
    }

    fn prefixes(&self) -> Vec<(String, String)> {
        self.state
            .upgrade()
            .map(|s| s.store.prefixes().into_iter().collect())
            .unwrap_or_default()
    }

    fn inference(&self) -> Option<Inference> {
        inference(&*self.state.upgrade()?)
    }

    fn aggregate_errors(&self) -> crate::sparql::AggregateErrors {
        self.state
            .upgrade()
            .map(|s| s.store.aggregate_errors())
            .unwrap_or_default()
    }

    fn stored_query(&self, name: &str) -> Result<String> {
        let state = self
            .state
            .upgrade()
            .ok_or_else(|| Error::invalid("the dataset is closed"))?;
        state
            .queries
            .get(name, None)
            .map(|s| s.definition.query)
            .ok_or_else(|| crate::incr::error("invalid-view", format!("no stored query {name:?}")))
    }
}

/// What the dataset's queries read beyond the stored quads, as
/// [`Dataset::query_options`] sets it: RDFS on read, and the graph of materialized
/// inferences while the dataset has a reasoning record. Views and live queries evaluate
/// their whole query again with it.
#[doc(hidden)]
pub fn inference(state: &DatasetState) -> Option<Inference> {
    let (rdfs, extra) = crate::reasoning::mode::materialized(state);
    Inference::new(rdfs, extra)
}

/// Answers `SERVICE view:read` for a dataset's queries.
#[derive(Debug)]
pub(crate) struct Source {
    pub(crate) evaluated: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub(crate) state: crate::dataset::StateReference,
}

/// Install request-local tracking for a historical query.
#[doc(hidden)]
pub fn tracked_source(
    ds: &Dataset,
    evaluated: Arc<std::sync::atomic::AtomicBool>,
) -> Arc<dyn ViewSource> {
    Arc::new(Source {
        state: ds.state_reference(),
        evaluated: Some(evaluated),
    })
}

impl ViewSource for Source {
    fn support_rows(
        &self,
        open: &ViewOpen<'_>,
        triple: Option<&oxrdf::Triple>,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<ViewRows> {
        let state = self
            .state
            .try_upgrade()?
            .ok_or_else(|| Error::invalid("the dataset is closed"))?;
        start(&state, None);
        let rt = state.views.clone();
        drop(state);
        rt.support_rows(open, triple, check, admit)
    }
    fn read_view(&self, r: &ViewRead<'_>) -> Result<ViewRows> {
        let state = self
            .state
            .try_upgrade()?
            .ok_or_else(|| Error::invalid("the dataset is closed"))?;
        start(&state, None);
        let rt = state.views.clone();
        drop(state);
        rt.read(r)
    }
    fn read_view_with_check(
        &self,
        r: &ViewRead<'_>,
        check: &dyn Fn() -> Result<()>,
        cancellation: &dyn Fn() -> crate::task::Cancellation,
    ) -> Result<ViewRows> {
        let state = self
            .state
            .try_upgrade()?
            .ok_or_else(|| Error::invalid("the dataset is closed"))?;
        start(&state, None);
        let rt = state.views.clone();
        drop(state);
        rt.read_tracked(r, check, cancellation, self.evaluated.as_deref())
    }
    fn streams_views(&self) -> bool {
        true
    }
    fn open_view(
        &self,
        open: &ViewOpen<'_>,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<OpenedView> {
        let state = self
            .state
            .try_upgrade()?
            .ok_or_else(|| Error::invalid("the dataset is closed"))?;
        start(&state, None);
        let rt = state.views.clone();
        drop(state);
        let opened = rt.open_view(open, check, admit)?;
        if matches!(opened, OpenedView::Rebuild(_))
            && let Some(flag) = &self.evaluated
        {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
        Ok(opened)
    }
    fn view_reading(
        &self,
        name: &str,
        deadline: Option<std::time::Instant>,
    ) -> Option<crate::sparql::AggregateErrors> {
        let state = self.state.try_upgrade().ok()??;
        state.views.view_reading(name, deadline)
    }
}

/// Start the thread that runs the views' passes, with `host` (the library's own when
/// `None` and no host is set). Later calls do nothing.
pub(crate) fn start(state: &Arc<DatasetState>, host: Option<Arc<dyn Host>>) {
    if let Some(h) = host {
        state.views.set_host(h);
    }
    state.views_worker.get_or_init(|| {
        if !state.views.has_host() {
            state.views.set_host(Arc::new(LibraryHost {
                state: state.reference.clone(),
            }));
        }
        let weak = state.reference.clone();
        let name = format!("sparkles-views-{}", state.name.as_deref().unwrap_or("ds"));
        let name: String = name.chars().take(15).collect();
        // The last Dataset handle closes the runtime before releasing its state.
        let handle = state
            .views
            .spawn_worker(name, state.store.subscribe_commits(), move || {
                weak.upgrade().map(StoreRef)
            })
            .inspect_err(|e| tracing::error!("the views' worker did not start: {e}"))
            .ok();
        Arc::new(crate::dataset::ViewsWorker(parking_lot::Mutex::new(handle)))
    });
}

/// Bring the views maintained at commit to the head, so that the dataset's first write
/// already maintains them and a view with `onFailure: reject` can refuse it. Starts the
/// passes when there are such views and does nothing otherwise.
pub(crate) fn prepare(state: &Arc<DatasetState>) {
    if state.views.has_commit_views() {
        start(state, None);
        state.views.prepare_commit_views(&state.store);
    }
}

/// A store reached through its dataset, which keeps it open for a round.
struct StoreRef(Arc<DatasetState>);

impl std::ops::Deref for StoreRef {
    type Target = crate::store::Store;
    fn deref(&self) -> &crate::store::Store {
        &self.0.store
    }
}

impl Dataset {
    /// The incremental views (spec F13).
    pub fn views(&self) -> Views {
        Views { ds: self.clone() }
    }

    /// Start the views' passes with `host`, which resolves view principals, before any
    /// other use: the server does this when it opens a dataset. Without it, the first
    /// use starts them with the library's host, under which every principal reads every
    /// quad.
    pub fn start_views(&self, host: Arc<dyn Host>) {
        start(&self.inner, Some(host));
    }

    /// Bring the views maintained at commit to the head before the dataset is written to.
    /// Opening a dataset does it, unless
    /// [`defer_views`](crate::DatasetOptions::defer_views) leaves it to a server that
    /// installs its own host first. The caller must not hold the dataset's writer.
    #[doc(hidden)]
    pub fn prepare_views(&self) {
        prepare(&self.inner);
    }

    /// [`prepare_views`](Self::prepare_views) after `before`, such as the installation of
    /// a host, once per opening of the dataset. A concurrent call waits for the first one,
    /// so no caller goes on while a view is not prepared, and no second installation of a
    /// host interrupts the evaluation. `before` must not look the dataset up.
    #[doc(hidden)]
    pub fn prepare_views_once(&self, before: impl FnOnce()) {
        // An evaluation returns memory, which can call a waiter of the pool back on this
        // thread. A callback that looks the dataset up would wait for this very call, so
        // the callbacks run after it.
        crate::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
            self.inner.views_prepared.get_or_init(|| {
                before();
                self.prepare_views();
            });
        });
    }

    /// Subscribe to `query`, a SELECT, ASK or CONSTRUCT query that a view could be
    /// (spec F13 §2.3). The first event is the result, and each commit that changes
    /// it sends the change.
    pub fn live(&self, query: &str, o: &LiveOptions) -> Result<LiveQuery> {
        self.live_as(query, None, o)
    }

    /// [`live`](Self::live) read with the view `access` of a caller.
    pub fn live_as(
        &self,
        query: &str,
        access: Option<Arc<GraphAccess>>,
        o: &LiveOptions,
    ) -> Result<LiveQuery> {
        start(&self.inner, None);
        self.inner.views.live(&self.inner.store, query, access, o)
    }

    /// Subscribe for HTTP delivery through `LiveQuery::recv_leased`.
    #[doc(hidden)]
    pub fn live_paged_as(
        &self,
        query: &str,
        access: Option<Arc<GraphAccess>>,
        o: &LiveOptions,
    ) -> Result<LiveQuery> {
        start(&self.inner, None);
        self.inner
            .views
            .subscribe(&self.inner.store, query, access, o, true)
    }

    /// Attach an internal circuit for server code (spec F13 §3.6): a circuit that no
    /// user defined, which no view listing, read, rebuild or removal reaches. Only the
    /// embedding process constructs an [`InternalAccess`](crate::incr::InternalAccess),
    /// and the bindings and the server's routes never offer this method to callers.
    pub fn attach_internal(
        &self,
        spec: crate::incr::InternalSpec,
        access: crate::incr::InternalAccess,
    ) -> Result<crate::incr::InternalCircuit> {
        start(&self.inner, None);
        self.inner
            .views
            .attach_internal(&self.inner.store, spec, access)
    }
}

impl Views {
    fn rt(&self) -> &Arc<crate::incr::Runtime> {
        start(&self.ds.inner, None);
        &self.ds.inner.views
    }

    /// Every view with its state, by name.
    pub fn list(&self) -> Vec<ViewInfo> {
        self.rt().list(&self.ds.inner.store)
    }

    /// Whether a reader with `access` may read view `name`'s rows and what they
    /// disclose, such as their count (`None`: every graph). It writes no audit
    /// record.
    pub fn readable_by(&self, name: &str, access: Option<&Arc<GraphAccess>>) -> bool {
        self.rt().readable_by(name, access)
    }

    /// Whether a reader with `access` may `op` view `name` (spec F13 §6.1), recorded
    /// in the audit log as [`ViewAccessEvent`](crate::incr::ViewAccessEvent)
    /// describes. Surfaces that read or watch a view for a caller ask this first.
    ///
    /// `access: None` is a reader of every quad, which is always allowed. A surface
    /// that decides for a request checks first that the request may read the dataset,
    /// and only then passes the request's view of it.
    pub fn authorize(
        &self,
        name: &str,
        access: Option<&Arc<GraphAccess>>,
        op: crate::incr::ViewOp,
    ) -> Result<crate::incr::ViewDecision> {
        self.rt().authorize_view(name, access, op)
    }

    /// The counters of the cache of decisions on who reads which view.
    pub fn auth_stats(&self) -> crate::incr::ViewAuthStats {
        self.rt().view_auth_stats()
    }

    /// View `name` with its state and whether a reader with `access` may read its rows
    /// and what they disclose, decided on the same definition as the state (`None`:
    /// no such view). It writes no audit record.
    pub fn get_readable(
        &self,
        name: &str,
        access: Option<&Arc<GraphAccess>>,
    ) -> Option<(ViewInfo, bool)> {
        self.rt()
            .get_readable(&self.ds.inner.store, name, access)
            .ok()
    }

    /// Every view with its state and whether a reader with `access` may read it, as
    /// [`get_readable`](Self::get_readable) decides. It writes no audit record.
    pub fn list_readable(&self, access: Option<&Arc<GraphAccess>>) -> Vec<(ViewInfo, bool)> {
        self.rt().list_readable(&self.ds.inner.store, access)
    }

    /// A value that changes whenever a view is defined, replaced, removed or attached
    /// again. A caller that reads one view several times compares it before and after.
    pub(crate) fn definition_epoch(&self) -> (u64, u64, u64) {
        self.rt().definition_epoch()
    }

    /// View `name` with its state, or `None`.
    pub fn get(&self, name: &str) -> Option<ViewInfo> {
        self.rt().get(&self.ds.inner.store, name).ok()
    }

    /// Define or replace view `name`. Its first evaluation runs on the views' thread;
    /// [`wait_built`](Self::wait_built) waits for it.
    pub fn put(&self, name: &str, def: ViewDef) -> Result<ViewInfo> {
        if matches!(self.ds.inner.store, StoreHandle::Branch(_)) {
            return Err(crate::incr::error(
                "unsupported-option",
                "view definitions belong to main",
            ));
        }
        self.rt().put(&self.ds.inner.store, name, def)
    }

    /// Remove view `name` and its state; whether it existed. The triples that a `graph`
    /// view wrote stay in its graph, which then belongs to no view.
    pub fn delete(&self, name: &str) -> Result<bool> {
        self.delete_with(name, false)
    }

    /// [`delete`](Self::delete), and with `drop_graph` also the triples of a `graph`
    /// view's output graph on every branch.
    pub fn delete_with(&self, name: &str, drop_graph: bool) -> Result<bool> {
        let store = &self.ds.inner.store;
        match self.rt().remove(store, name, drop_graph, |_| Ok(())) {
            Ok(()) => Ok(true),
            Err(Error::Component(c)) if c.code == "view-not-found" => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Evaluate view `name` again from scratch, lifting a suspension.
    pub fn rebuild(&self, name: &str) -> Result<()> {
        self.rt().rebuild(name)
    }

    /// Stop the first evaluation or the rebuild of view `name`, which stays suspended as
    /// `cancelled` until it is rebuilt. Whether it was still building.
    pub fn cancel_build(&self, name: &str) -> Result<bool> {
        self.rt().cancel_build(name, None)
    }

    /// The output graphs of `graph` views and those that hold undeclassified data, in
    /// IRI order.
    pub fn graphs(&self) -> Result<Vec<ViewGraphInfo>> {
        let (graphs, _) = crate::incr::graphs::read(&self.ds.inner.store)?;
        Ok(graphs
            .graphs
            .into_iter()
            .map(|(graph, g)| ViewGraphInfo {
                graph,
                view: g.view,
                undeclassified: g.undeclassified,
            })
            .collect())
    }

    /// Remove the mark of `graph`, so that a policy that restricts reads no longer hides
    /// it, now and in the past, from readers whom its rules admit. Whether it was marked.
    pub fn declassify_graph(&self, graph: &str) -> Result<bool> {
        self.rt().declassify_graph(&self.ds.inner.store, graph)
    }

    /// Wait until view `name` has been evaluated, at most `timeout`. A `graph` view has
    /// then also written its graph.
    pub fn wait_built(&self, name: &str, timeout: Duration) -> Result<ViewInfo> {
        self.rt().wait_built(name, timeout)
    }

    /// [`wait_built`](Self::wait_built), ended early by an error of `check`.
    pub fn wait_built_checked(
        &self,
        name: &str,
        timeout: Duration,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ViewInfo> {
        self.rt().wait_built_checked(name, timeout, check)
    }

    /// The rows of view `name` at the head commit, waiting for it as `SERVICE
    /// view:read` does.
    pub fn read(&self, name: &str) -> Result<ViewRows> {
        let snap = self.ds.inner.store.snapshot();
        self.rt().read(&ViewRead {
            name,
            at: snap.commit,
            snap: Some(&snap),
            allow_stale: false,
            caller: None,
            deadline: None,
            aggregate_errors: None,
            memory_parent: None,
            memory_pool: self.ds.inner.pool.as_ref(),
            max_memory_bytes: None,
        })
    }

    /// Run a worker round and report whether it completed before the timeout.
    pub fn settle_checked(&self, timeout: Duration) -> bool {
        self.rt().settle_checked(timeout)
    }

    /// Wait for one round of the views' thread, at most `timeout`: the views defined
    /// in the dataset are then attached and recovered.
    pub fn settle(&self, timeout: Duration) {
        self.rt().settle(timeout);
    }

    /// The plan `query` would have as a view, with each operator's mode.
    pub fn explain(&self, query: &str) -> Result<(Kind, PlanNode)> {
        self.rt().explain(query, None)
    }
}

#[cfg(test)]
#[path = "views_tests.rs"]
mod tests;
