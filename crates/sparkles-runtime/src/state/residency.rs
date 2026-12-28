//! Demand admission, after the route's permission checks. The flight owns
//! recovery. Dropping any waiter (including its creator) only drops a receiver.
use super::*;
use crate::auth::Principal;
use crate::http::{ApiError, err_code, unavailable_error};
use axum::body::{Body, Bytes};
use axum::http::StatusCode;
use axum::response::Response;
use futures_util::{FutureExt, future::Shared};
use std::collections::HashMap;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Key {
    Main(Uuid),
    Branch(u64, Uuid),
}

type Opened = Result<Arc<Dataset>, (StatusCode, serde_json::Value)>;

struct Flight {
    result: Shared<oneshot::Receiver<Opened>>,
    retry: Option<Instant>,
}

#[derive(Default)]
pub struct Residency {
    /// Leave eligible persistent registrations closed at startup.
    pub lazy: bool,
    /// Minimum quiet interval after the last lease. None disables unloading.
    pub idle: Option<Duration>,
    flights: Mutex<HashMap<Key, Flight>>,
    closing: Mutex<BTreeMap<String, watch::Receiver<()>>>,
    last: Mutex<HashMap<u64, Instant>>,
}

impl Residency {
    pub(crate) fn enabled(&self) -> bool {
        self.lazy || self.idle.is_some()
    }

    fn due(&self, id: u64, now: Instant, idle: Duration) -> bool {
        now.saturating_duration_since(*self.last.lock().entry(id).or_insert(now)) >= idle
    }
}

fn retry() -> ApiError {
    err_code(
        StatusCode::SERVICE_UNAVAILABLE,
        "dataset-opening",
        "dataset admission changed, retry",
    )
}

impl AppState {
    // No scheduler handoff exists for these owners. Include pending and
    // expired deadlines, even before the first scheduler pass after restart.
    pub(crate) fn background_owner(&self, name: &str) -> bool {
        #[cfg(feature = "backup")]
        if self.backup.as_ref().is_some_and(|b| {
            b.registry.policies.read().values().any(|entry| {
                entry
                    .config
                    .datasets
                    .iter()
                    .any(|pattern| sparkles::backup::policy::matches_dataset(pattern, name))
            })
        }) {
            return true;
        }
        self.replication.follower(name).is_some()
            || self.replication.is_startup_fenced(name)
            || self.watches.snapshot(self).map_or(true, |(watches, _, _)| {
                watches.iter().any(|w| w.dataset == name)
            })
            || self
                .tasks
                .lock()
                .iter()
                .any(|task| task.dataset == name && task.active())
    }

    pub(crate) fn prepare_open(&self, ds: &sparkles::Dataset) -> sparkles::Result<()> {
        crate::governance::enforce_dataset(self, ds)?;
        let dataset = ds.name().unwrap_or_default().to_owned();
        crate::http::prepare_views(self, &dataset, ds);
        if self.residency.enabled() {
            for name in ds.store().background_branches()? {
                crate::http::prepare_views(self, &dataset, &ds.branch(&name)?);
            }
        }
        Ok(())
    }

    async fn flight(
        self: &Arc<Self>,
        key: Key,
        open: impl FnOnce(&Arc<Self>) -> Result<Arc<Dataset>, ApiError> + Send + 'static,
    ) -> Result<Arc<Dataset>, ApiError> {
        let rx = {
            let mut flights = self.residency.flights.lock();
            let now = Instant::now();
            flights.retain(|_, f| f.retry.is_none_or(|until| now < until));
            if let Some(f) = flights.get(&key) {
                f.result.clone()
            } else {
                let permit = self.workers.enter().ok_or_else(retry)?;
                // Only waiters may retain a successful open. A watch sender can
                // wake receivers on close before it drops the stored dataset.
                let (tx, rx) = oneshot::channel();
                let rx = rx.shared();
                flights.insert(
                    key,
                    Flight {
                        result: rx.clone(),
                        retry: None,
                    },
                );
                let st = self.clone();
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(&st)))
                            .unwrap_or_else(|_| Err(retry()))
                            .map_err(ApiError::into_parts);
                    let mut flights = st.residency.flights.lock();
                    if result.is_err() {
                        if let Some(f) = flights.get_mut(&key) {
                            f.retry = Some(Instant::now() + Duration::from_secs(1));
                        }
                    } else {
                        flights.remove(&key);
                    }
                    drop(flights);
                    let _ = tx.send(result);
                    drop(_permit);
                });
                rx
            }
        };
        rx.await
            .map_err(|_| retry())?
            .map_err(|(s, v)| ApiError(s, v))
    }

    async fn admit_main(
        self: &Arc<Self>,
        name: &str,
        p: &Principal,
    ) -> Result<Option<Arc<Dataset>>, ApiError> {
        loop {
            if !self.access_current(p) {
                return Err(retry());
            }
            if let Some(ds) = self.get(name) {
                return Ok(Some(ds));
            }
            let closing = self.residency.closing.lock().get(name).cloned();
            if let Some(mut closing) = closing {
                let _ = closing.changed().await;
                continue;
            }
            let Some(epoch) = self.catalog.idle_epoch(name) else {
                return Ok(self.get(name));
            };
            let name = name.to_owned();
            let policy = self.access_epoch();
            let caller = p.clone();
            return self
                .flight(Key::Main(epoch), move |st| {
                    if st.phase() != crate::obs::Phase::Ready
                        || st.access_epoch() != policy
                        || !st.access_current(&caller)
                    {
                        return Err(retry());
                    }
                    let _role = st.replication.try_lock_role(&name).map_err(|_| retry())?;
                    if st
                        .catalog
                        .wake_registered(&name, epoch, |ds| {
                            st.prepare_open(ds)?;
                            if st.phase() != crate::obs::Phase::Ready || st.access_epoch() != policy
                            {
                                return Err(sparkles::Error::Cancelled);
                            }
                            Ok(())
                        })
                        .is_err()
                    {
                        return Err(st
                            .unavailable(&name)
                            .map_or_else(retry, |u| unavailable_error(&name, &u)));
                    }
                    st.get(&name).ok_or_else(retry)
                })
                .await
                .map(Some);
        }
    }

    /// For routes whose final permission check depends on a parsed body.
    /// Call only after the endpoint and dataset grants have passed.
    #[doc(hidden)]
    pub async fn admit_authorized(
        self: &Arc<Self>,
        name: &str,
        branch: Option<&str>,
        p: &Principal,
        uri: &axum::http::Uri,
    ) -> Result<Option<Lease>, ApiError> {
        if !self.residency.enabled() || self.phase() != crate::obs::Phase::Ready {
            return Ok(None);
        }
        let timeout =
            crate::http::params::timeout_param(self, &crate::http::params::Params::from_query(uri));
        let pending = self.admit(name, branch, p);
        if timeout.is_zero() {
            return pending.await;
        }
        tokio::time::timeout(timeout, pending)
            .await
            .map_err(|_| crate::http::err(StatusCode::REQUEST_TIMEOUT, "dataset open timed out"))?
    }

    /// [`admit_authorized`](Self::admit_authorized) without a time limit, for a caller that
    /// bounds the wait by the deadline of its own request.
    pub async fn admit_resident(
        self: &Arc<Self>,
        name: &str,
        branch: Option<&str>,
        p: &Principal,
    ) -> Result<Option<Lease>, ApiError> {
        if !self.residency.enabled() || self.phase() != crate::obs::Phase::Ready {
            return Ok(None);
        }
        self.admit(name, branch, p).await
    }

    async fn admit(
        self: &Arc<Self>,
        name: &str,
        branch: Option<&str>,
        p: &Principal,
    ) -> Result<Option<Lease>, ApiError> {
        if !self.access_current(p) {
            return Err(retry());
        }
        let Some(main) = self.admit_main(name, p).await? else {
            return Ok(None);
        };
        if !self.access_current(p) || !self.is_live_opening(name, main.open_id) {
            return Err(retry());
        }
        let mut lease = Lease {
            state: Arc::downgrade(self),
            main: main.clone(),
            member: None,
        };
        if let Some(branch) = branch.filter(|b| *b != sparkles::branch::MAIN)
            && !main.offline.load(Ordering::Acquire)
        {
            let id = main.store.branch_id_of(branch)?;
            let cached = main
                .branches
                .lock()
                .get(branch)
                .filter(|ds| ds.store.branch_id() == id)
                .cloned();
            let member = match cached {
                Some(ds) => ds,
                None => {
                    let owner = main.clone();
                    let b = branch.to_owned();
                    let caller = p.clone();
                    self.flight(Key::Branch(main.open_id, id), move |st| {
                        if st.phase() != crate::obs::Phase::Ready
                            || !st.access_current(&caller)
                            || !st.is_live_opening(&owner.name, owner.open_id)
                        {
                            return Err(retry());
                        }
                        st.branch_dataset_by_id(&owner, &b, id).map_err(Into::into)
                    })
                    .await?
                }
            };
            if !self.access_current(p) || main.store.branch_id_of(branch)? != id {
                return Err(retry());
            }
            lease.member = Some(member);
        }
        Ok(Some(lease))
    }

    fn sweep_branches(&self, main: &Arc<Dataset>, now: Instant, idle: Duration) -> bool {
        // Internal operations can open a member without routing a request.
        // Keep a resident handle across lookup so this cannot wake cold data.
        if let Some(set) = main.store.branch_set() {
            for member in set.open_stores() {
                let name = member.branch_name();
                if !main.branches.lock().contains_key(&name) {
                    let _ = self.branch_dataset_by_id(main, &name, member.branch_id());
                }
            }
        }
        let mut refused = false;
        let names: Vec<_> = main.branches.lock().keys().cloned().collect();
        for name in names {
            let Some(branch) = main.branches.lock().get(&name).cloned() else {
                continue;
            };
            let open_id = branch.open_id;
            let id = branch.store.branch_id();
            if Arc::strong_count(&branch) > 2
                || self.compaction.pending(&branch)
                || branch.dataset.idle_pinned()
            {
                self.residency.last.lock().insert(open_id, now);
                continue;
            }
            if !self.residency.due(open_id, now, idle) {
                continue;
            }
            let mut cache = main.branches.lock();
            if Arc::strong_count(&branch) != 2
                || !self.residency.due(open_id, now, idle)
                || !cache.get(&name).is_some_and(|b| Arc::ptr_eq(b, &branch))
            {
                continue;
            }
            // The library requires the last facade lease.
            drop(branch);
            let branch = cache.remove(&name).expect("checked above");
            let mut route = match Arc::try_unwrap(branch) {
                Ok(route) => route,
                Err(branch) => {
                    cache.insert(name, branch);
                    continue;
                }
            };
            // Store disposal can call a guard that looks up a sibling route.
            drop(cache);
            drop(route.dataset);
            if !main.dataset.unload_branch(&name, id, open_id) {
                refused = true;
                let cached = main.dataset.cached_branch(&name);
                let mut cache = main.branches.lock();
                if cache.contains_key(&name) || main.store.branch_id_of(&name).ok() != Some(id) {
                    continue;
                }
                if let Ok(Some(dataset)) = cached
                    && dataset.state().open_id == open_id
                    && dataset.store().branch_id() == id
                {
                    route.dataset = dataset;
                    cache.insert(name, Arc::new(route));
                } else {
                    // A store-level veto can follow a successful facade close.
                    // Rebuild through normal admission outside the routing lock.
                    drop(cache);
                    let _ = self.branch_dataset_by_id(main, &name, id);
                }
            }
        }
        !refused && main.branches.lock().is_empty()
    }

    pub(crate) fn sweep_idle(&self, now: Instant) {
        let Some(idle) = self.residency.idle else {
            return;
        };
        let mut live = BTreeSet::new();
        for (name, ds) in self.open_datasets() {
            let open_id = ds.open_id;
            live.insert(open_id);
            live.extend(ds.branches.lock().values().map(|b| b.open_id));
            if ds.kind != DbType::Persistent
                || ds.ephemeral
                || ds.offline.load(Ordering::Acquire)
                || self.background_owner(&name)
            {
                continue;
            }
            if !self.sweep_branches(&ds, now, idle)
                || Arc::strong_count(&ds) != 2
                || self.compaction.pending(&ds)
                || ds.dataset.idle_pinned()
            {
                self.residency.last.lock().insert(open_id, now);
                continue;
            }
            if !self.residency.due(open_id, now, idle) {
                continue;
            }
            let Ok(_role) = self.replication.try_lock_role(&name) else {
                continue;
            };
            let (tx, rx) = watch::channel(());
            self.residency.closing.lock().insert(name.clone(), rx);
            drop(ds);
            if let Ok((mut leaving, Some(cached))) = self.leave_and_take_cached(&name, None) {
                if cached.open_id == open_id
                    && Arc::strong_count(&cached) == 1
                    && self.residency.due(open_id, now, idle)
                    && !self.background_owner(&name)
                {
                    drop(cached);
                    if let Err(e) = self
                        .catalog
                        .unload_idle(&name, open_id, |id, store| leaving.observe_close(id, store))
                    {
                        tracing::debug!(dataset = %name, %e, "idle close deferred");
                    }
                } else {
                    self.routing.lock().insert(name.clone(), cached);
                }
            }
            // A reversible refusal retains the library allocation. Rebuild
            // routing so the next sweep still observes it even without traffic.
            let _ = self.get(&name);
            self.residency.closing.lock().remove(&name);
            drop(tx);
        }
        self.residency.last.lock().retain(|id, _| live.contains(id));
    }
}

// The HTTP body, a writer, a task and a caller holding an Arc all own the
// same routing allocation. The catalog independently checks library leases.
#[doc(hidden)]
pub struct Lease {
    state: std::sync::Weak<AppState>,
    main: Arc<Dataset>,
    member: Option<Arc<Dataset>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(st) = self.state.upgrade()
            && st.residency.idle.is_some()
        {
            let mut last = st.residency.last.lock();
            let now = Instant::now();
            last.insert(self.main.open_id, now);
            if let Some(b) = &self.member {
                last.insert(b.open_id, now);
            }
        }
    }
}

impl Lease {
    pub fn hold(self, response: Response) -> Response {
        hold_response(response, self)
    }
}

/// Keep a request's catalog or residency lease until the response body
/// finishes or the receiver disconnects, preserving headers and trailers.
pub fn hold_response<T: Send + 'static>(response: Response, lease: T) -> Response {
    response.map(|inner| {
        Body::new(LeasedBody {
            inner,
            _lease: Box::new(lease),
        })
    })
}

struct LeasedBody {
    inner: Body,
    _lease: Box<dyn Send>,
}

impl http_body::Body for LeasedBody {
    type Data = Bytes;
    type Error = axum::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{obs::Phase, startup};
    use axum::{Router, extract::Request, routing::get};
    use tower::ServiceExt;

    fn state(dir: &Path, opts: StoreOptions) -> AppState {
        let (mut st, _) = AppState::builder(dir, opts, Duration::from_secs(10))
            .build_deferred()
            .unwrap();
        st.residency.lazy = true;
        st.residency.idle = Some(Duration::from_secs(1));
        st
    }

    fn start(st: AppState) -> Arc<AppState> {
        let pending = st.catalog.opening();
        let st = Arc::new(st);
        let (tx, rx) = std::sync::mpsc::channel();
        let opening = startup::spawn(
            st.clone(),
            pending,
            Default::default(),
            move |_, _| {
                tx.send(()).unwrap();
                Ok(())
            },
            |e| panic!("{e}"),
        );
        rx.recv_timeout(Duration::from_secs(15)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !opening.is_finished() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        opening.stop_and_join();
        assert_eq!(st.phase(), Phase::Ready);
        st
    }

    fn route(st: Arc<AppState>) -> Router {
        Router::new()
            .route("/{ds}/query", get(|| async { "result" }))
            .layer(axum::middleware::from_fn_with_state(
                st,
                crate::auth::middleware,
            ))
    }

    fn request() -> Request {
        Request::builder()
            .uri("/ds/query")
            .header("host", "localhost")
            .body(Body::empty())
            .unwrap()
    }

    fn seed() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let cat = sparkles::Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("ds", &Default::default()).unwrap();
        ds.create_branch("dev", &Default::default()).unwrap();
        dir
    }

    #[cfg(feature = "auth")]
    #[tokio::test]
    async fn unauthorized_request_does_not_attempt_first_open() {
        let dir = seed();
        let mut st = state(dir.path(), Default::default());
        let path = dir.path().join("auth.toml");
        std::fs::write(&path, "version = 1").unwrap();
        st.auth = crate::auth::load(Some(&path), dir.path(), "127.0.0.1", false).unwrap();
        let st = start(st);
        let epoch = st.catalog.idle_epoch("ds").unwrap();
        std::fs::rename(dir.path().join("databases/ds"), dir.path().join("away")).unwrap();
        let response = route(st.clone()).oneshot(request()).await.unwrap();
        assert!(response.status().is_client_error(), "{}", response.status());
        assert_eq!(st.catalog.idle_epoch("ds"), Some(epoch));
        assert!(st.catalog.refusal("ds").is_none());
    }

    #[cfg(feature = "auth")]
    #[tokio::test]
    async fn denied_form_targets_never_start_branch_recovery() {
        use crate::auth::{Endpoint, Level};
        use crate::http::branches::{SelectedBranch, check};
        let dir = seed();
        let mut st = state(dir.path(), Default::default());
        let path = dir.path().join("auth.toml");
        std::fs::write(
            &path,
            r#"version = 1
[[anonymous.grants]]
dataset = "ds"
level = "read"
branches = ["main"]
"#,
        )
        .unwrap();
        st.auth = crate::auth::load(Some(&path), dir.path(), "127.0.0.1", false).unwrap();
        let st = start(st);
        let handler = axum::routing::post(
            |axum::Extension(p): axum::Extension<Principal>| async move {
                check(&p, "ds", "dev", Level::Write, Some(Endpoint::Update))
            },
        );
        let app = Router::new()
            .route("/api/v1/datasets/{ds}/forms/check", handler.clone())
            .route("/api/v1/datasets/{ds}/forms/save", handler)
            .layer(axum::middleware::from_fn_with_state(
                st.clone(),
                crate::auth::middleware,
            ));
        for action in ["check", "save"] {
            let request = Request::builder()
                .method("POST")
                .uri(format!("/api/v1/datasets/ds/forms/{action}?branch=dev"))
                .header("host", "localhost")
                .extension(SelectedBranch("dev".into()))
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            let main = st.get("ds").unwrap();
            assert!(main.store.branch_set().unwrap().open_stores().is_empty());
            assert!(main.branches.lock().is_empty());
        }
    }

    #[tokio::test]
    async fn failed_demand_has_bounded_backoff_and_never_creates_a_replacement() {
        let dir = seed();
        let st = start(state(dir.path(), Default::default()));
        let key = Key::Main(st.catalog.idle_epoch("ds").unwrap());
        let root = dir.path().join("databases/ds");
        let away = dir.path().join("away");
        std::fs::rename(&root, &away).unwrap();
        let p = Principal::local();
        assert!(st.admit("ds", None, &p).await.is_err());
        assert!(!root.exists());
        assert!(!st.catalog.is_opening("ds"));
        assert!(st.catalog.refusal("ds").is_some());
        std::fs::rename(away, root).unwrap();
        {
            let mut flights = st.residency.flights.lock();
            let flight = flights.get_mut(&key).unwrap();
            assert!(flight.retry.is_some());
            flight.retry = Some(Instant::now());
        }
        let lease = st.admit("ds", None, &p).await.ok().flatten().unwrap();
        assert!(lease.main.store.branch_id_of("dev").is_ok());
        assert!(st.catalog.refusal("ds").is_none());
    }

    #[tokio::test]
    async fn stream_and_history_lease_survive_sweep_then_branch_and_parent_reopen() {
        let dir = seed();
        let st = start(state(dir.path(), Default::default()));
        assert!(matches!(
            st.lookup("ds"),
            Lookup::Unavailable(Unavailable::Idle)
        ));
        let response = route(st.clone()).oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let open = st.get("ds").unwrap().open_id;
        let sweep = || st.sweep_idle(Instant::now() + Duration::from_secs(60));
        sweep();
        assert_eq!(st.get("ds").unwrap().open_id, open);
        let capture = st
            .get("ds")
            .unwrap()
            .store
            .backup_capture("history")
            .unwrap();
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 32)
                .await
                .unwrap(),
            "result"
        );
        sweep();
        assert_eq!(st.get("ds").unwrap().open_id, open);
        drop(capture);
        let subscription = st.get("ds").unwrap().store.subscribe_commits();
        st.sweep_idle(Instant::now() + Duration::from_secs(90));
        assert_eq!(st.get("ds").unwrap().open_id, open);
        drop(subscription);
        let p = Principal::local();
        let lease = st
            .admit("ds", Some("dev"), &p)
            .await
            .ok()
            .flatten()
            .unwrap();
        let id = lease.member.as_ref().unwrap().open_id;
        sweep();
        assert_eq!(st.get("ds").unwrap().open_id, open);
        drop(lease);
        sweep();
        st.sweep_idle(Instant::now() + Duration::from_secs(120));
        assert!(st.get("ds").is_none());
        let lease = st
            .admit("ds", Some("dev"), &p)
            .await
            .ok()
            .flatten()
            .unwrap();
        assert_ne!(lease.main.open_id, open);
        assert_ne!(lease.member.as_ref().unwrap().open_id, id);
    }

    #[tokio::test]
    async fn first_idle_sweep_closes_fresh_branch_and_parent() {
        let dir = seed();
        let st = start(state(dir.path(), Default::default()));
        let p = Principal::local();
        for round in 0..20 {
            let lease = st
                .admit("ds", Some("dev"), &p)
                .await
                .ok()
                .flatten()
                .unwrap();
            drop(lease);
            st.sweep_idle(Instant::now() + Duration::from_secs(60));
            assert!(st.catalog.idle_epoch("ds").is_some(), "round {round}");
        }
    }

    #[tokio::test]
    async fn branch_close_callback_can_look_up_a_sibling() {
        use sparkles::guard::{Candidate, CommitGuard, ValidationSummary};

        struct OnClose(Box<dyn Fn() + Send + Sync>);
        impl CommitGuard for OnClose {
            fn check(&self, _: &Candidate<'_>) -> sparkles::Result<ValidationSummary> {
                unreachable!("no writes after guard installation")
            }
            fn describe(&self) -> String {
                "look up a sibling on close".into()
            }
            fn close(&self, _: &sparkles::commit::CommitInfo, _: &sparkles::store::Snapshot) {
                (self.0)();
            }
        }

        let dir = seed();
        let st = start(state(dir.path(), Default::default()));
        let lease = st
            .admit("ds", Some("dev"), &Principal::local())
            .await
            .ok()
            .flatten()
            .unwrap();
        let id = lease
            .main
            .dataset
            .create_branch("other", &Default::default())
            .unwrap()
            .id;
        let sibling = st.branch_dataset_by_id(&lease.main, "other", id).unwrap();
        let state = Arc::downgrade(&st);
        let parent = Arc::downgrade(&lease.main);
        let (seen, lookup) = std::sync::mpsc::channel();
        let guard = OnClose(Box::new(move || {
            let main = parent.upgrade().unwrap();
            let other = state
                .upgrade()
                .unwrap()
                .branch_dataset_by_id(&main, "other", id)
                .unwrap();
            seen.send(other.open_id).unwrap();
        }));
        lease
            .member
            .as_ref()
            .unwrap()
            .store
            .set_guard(Some(Arc::new(guard)));
        drop(lease);

        // Bound the synchronous sweep even if the callback blocks on the routing mutex.
        let (done, finished) = std::sync::mpsc::channel();
        let worker = st.clone();
        let sweep = std::thread::spawn(move || {
            worker.sweep_idle(Instant::now() + Duration::from_secs(60));
            done.send(()).unwrap();
        });
        finished
            .recv_timeout(Duration::from_secs(15))
            .expect("branch close deadlocked");
        sweep.join().unwrap();
        assert_eq!(lookup.try_recv().unwrap(), sibling.open_id);
        assert!(!st.get("ds").unwrap().branches.lock().contains_key("dev"));
    }

    #[tokio::test]
    async fn refused_branch_unload_keeps_the_route_and_parent() {
        let dir = seed();
        let st = start(state(dir.path(), Default::default()));
        let lease = st
            .admit("ds", Some("dev"), &Principal::local())
            .await
            .ok()
            .flatten()
            .unwrap();
        let parent = Arc::downgrade(&lease.main);
        let branch = lease.member.as_ref().unwrap().dataset.clone();
        let store = lease.main.store.branch("dev").unwrap().shared().unwrap();
        drop(lease);
        st.sweep_idle(Instant::now() + Duration::from_secs(60));
        let main = parent
            .upgrade()
            .expect("library lease must keep the parent route");
        assert_eq!(main.branches.lock()["dev"].open_id, branch.state().open_id);
        drop((main, branch));

        // A bare store handle can veto the final close after the facade is gone.
        st.sweep_idle(Instant::now() + Duration::from_secs(120));
        let main = parent
            .upgrade()
            .expect("store lease must keep the parent route");
        assert_eq!(
            main.branches.lock()["dev"].store.branch_id(),
            store.branch_id()
        );
        drop((main, store));
        let lease = st
            .admit("ds", Some("dev"), &Principal::local())
            .await
            .ok()
            .flatten()
            .unwrap();
        drop(lease);
        st.sweep_idle(Instant::now() + Duration::from_secs(180));
        assert!(st.catalog.idle_epoch("ds").is_some());
    }

    #[tokio::test]
    async fn independent_waiter_timeout_and_cancellation_leave_the_flight_live() {
        let dir = seed();
        let st = start(state(dir.path(), Default::default()));
        let key = Key::Main(st.catalog.idle_epoch("ds").unwrap());
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let worker = st.clone();
        let leader = tokio::spawn(async move {
            worker
                .flight(key, move |st| {
                    entered.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(10)).unwrap();
                    st.catalog
                        .wake_registered("ds", st.catalog.idle_epoch("ds").unwrap(), |_| Ok(()))
                        .unwrap();
                    Ok(st.get("ds").unwrap())
                })
                .await
        });
        ready.await.unwrap();
        leader.abort();
        let p = Principal::local();
        assert!(
            tokio::time::timeout(Duration::from_millis(10), st.admit("ds", None, &p))
                .await
                .is_err()
        );
        let survivor = st.admit("ds", None, &p);
        tokio::pin!(survivor);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut survivor)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        assert!(survivor.await.ok().flatten().is_some());
        assert!(st.residency.flights.lock().is_empty());
    }

    #[test]
    fn history_timer_is_resident_before_first_request_and_after_expiry() {
        let dir = seed();
        {
            let cat = sparkles::Catalog::open(dir.path(), Default::default()).unwrap();
            cat.get("ds")
                .unwrap()
                .store()
                .set_retention(sparkles::history::Retention {
                    keep_age_ms: Some(1),
                    ..Default::default()
                })
                .unwrap();
        }
        let st = start(state(dir.path(), Default::default()));
        let open = st.get("ds").unwrap().open_id;
        st.sweep_idle(Instant::now());
        st.sweep_idle(Instant::now() + Duration::from_secs(3600));
        assert_eq!(st.get("ds").unwrap().open_id, open);
    }
}
