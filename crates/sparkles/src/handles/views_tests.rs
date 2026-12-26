use super::*;
use crate::incr::LiveOptions;
use crate::sparql::rdfs::{RdfsOnRead, SchemaSource};

/// A view and live query compile the same RDFS rewrite as an ordinary read.
#[test]
fn rdfs_on_read_views_and_live_queries_compile_the_rewrite() {
    let ds = Dataset::memory();
    ds.update(
        "INSERT DATA { <urn:D> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:C> . \
             <urn:a> a <urn:D> }",
    )
    .unwrap();
    *ds.state().rdfs.write() = Some(Arc::new(RdfsOnRead::new(SchemaSource::Graph(None))));
    let q = "SELECT ?s WHERE { ?s a <urn:C> }";
    ds.views().put("v", ViewDef::table(q)).unwrap();
    ds.views().wait_built("v", Duration::from_secs(10)).unwrap();
    assert_eq!(ds.views().get("v").unwrap().evaluation_reason, None);
    assert_eq!(ds.views().read("v").unwrap().rows.len(), 1);
    let live = ds.live(q, &LiveOptions::default()).unwrap();
    let first = live.next_timeout(Duration::from_secs(10));
    assert!(
        matches!(&first, Some(crate::incr::LiveEvent::Snapshot { rows, .. }) if rows.len() == 1),
        "{first:?}"
    );
}

/// A host's temporary dataset reference must not let the final handle skip
/// waiting for the worker and leave the directory locked after drop returns.
#[test]
fn last_handle_waits_for_a_host_holding_the_dataset() {
    struct PausedHost {
        state: Weak<DatasetState>,
        entered: std::sync::mpsc::Sender<()>,
        release: parking_lot::Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl Host for PausedHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            unreachable!()
        }
        fn inference(&self) -> Option<Inference> {
            let state = self.state.upgrade().unwrap();
            self.entered.send(()).unwrap();
            self.release
                .lock()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            inference(&state)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    ds.start_views(Arc::new(PausedHost {
        state: Arc::downgrade(&ds.inner),
        entered: entered_tx,
        release: parking_lot::Mutex::new(release_rx),
    }));
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    let (done_tx, done) = std::sync::mpsc::channel();
    let closer = std::thread::spawn(move || {
        drop(ds);
        done_tx.send(()).unwrap();
    });
    let early = done.recv_timeout(Duration::from_millis(100));
    release.send(()).unwrap();
    closer.join().unwrap();
    assert!(
        matches!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
        "the last handle returned while the worker held the dataset"
    );
    let reopened = Dataset::open(dir.path()).unwrap();
    assert_eq!(reopened.store().snapshot().commit, 0);
}

/// Other handles keep the worker usable, and simultaneous final drops still
/// stop it before the directory is reopened.
#[test]
fn cloned_handles_close_the_worker_only_after_the_last_drop() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let clone = ds.clone();
    ds.views()
        .put("v", ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }"))
        .unwrap();
    drop(ds);
    clone.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    clone
        .views()
        .wait_built("v", Duration::from_secs(10))
        .unwrap();
    assert_eq!(clone.views().read("v").unwrap().rows.len(), 1);
    let barrier = Arc::new(std::sync::Barrier::new(8));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let ds = clone.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            drop(ds);
        }));
    }
    drop(clone);
    for handle in handles {
        handle.join().unwrap();
    }
    let reopened = Dataset::open(dir.path()).unwrap();
    assert_eq!(reopened.store().snapshot().commit, 1);
}

/// A panicking round releases the shutdown gate during unwinding.
#[test]
fn a_panicking_views_worker_does_not_hold_the_dataset_open() {
    struct PanickingHost(std::sync::mpsc::Sender<()>);
    impl Host for PanickingHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            unreachable!()
        }
        fn inference(&self) -> Option<Inference> {
            self.0.send(()).unwrap();
            panic!("worker fault");
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    ds.start_views(Arc::new(PanickingHost(entered_tx)));
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    drop(ds);
    let _reopened = Dataset::open(dir.path()).unwrap();
}

/// A host can release the last handle from a callback while the worker holds
/// the registry lock. Checkpointing must wait until that round ends.
#[test]
fn a_host_can_release_the_last_dataset_handle_during_a_round() {
    struct ReleasingHost {
        ds: parking_lot::Mutex<Option<Dataset>>,
        release: parking_lot::Mutex<std::sync::mpsc::Receiver<()>>,
        done: std::sync::mpsc::Sender<()>,
    }
    impl Host for ReleasingHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            unreachable!()
        }
        fn inference(&self) -> Option<Inference> {
            self.release
                .lock()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            drop(self.ds.lock().take());
            self.done.send(()).unwrap();
            None
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let state = ds.inner.clone();
    let rt = state.views.clone();
    let (release, release_rx) = std::sync::mpsc::channel();
    let (done_tx, done) = std::sync::mpsc::channel();
    let host = Arc::new(ReleasingHost {
        ds: parking_lot::Mutex::new(None),
        release: parking_lot::Mutex::new(release_rx),
        done: done_tx,
    });
    ds.start_views(host.clone());
    *host.ds.lock() = Some(ds);
    release.send(()).unwrap();
    done.recv_timeout(Duration::from_secs(10)).unwrap();
    // Join the deferred shutdown after the callback has released its locks.
    rt.close(&state.store);
    assert!(rt.is_closed());
    drop(state);
    let _reopened = Dataset::open(dir.path()).unwrap();
}

/// Synchronous host calls hold the registry too, even without a worker.
#[test]
fn a_synchronous_host_can_release_the_last_dataset_handle() {
    struct ReleasingHost(parking_lot::Mutex<Option<Dataset>>);
    impl Host for ReleasingHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            unreachable!()
        }
        fn inference(&self) -> Option<Inference> {
            drop(self.0.lock().take());
            None
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let state = ds.inner.clone();
    state
        .views
        .set_host(Arc::new(ReleasingHost(parking_lot::Mutex::new(Some(ds)))));
    let (done_tx, done) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        assert!(state.views.list(&state.store).is_empty());
        assert!(state.views.is_closed());
        done_tx.send(()).unwrap();
    });
    done.recv_timeout(Duration::from_secs(2))
        .expect("synchronous host shutdown deadlocked");
    reader.join().unwrap();
    let _reopened = Dataset::open(dir.path()).unwrap();
}

const CLOSE_QUERY: &str = "SELECT ?s WHERE { ?s <urn:p> ?o }";

struct ClosingHost {
    ds: parking_lot::Mutex<Option<Dataset>>,
    method: &'static str,
    call: usize,
    calls: std::sync::atomic::AtomicUsize,
    panic: bool,
}

impl ClosingHost {
    fn release(&self, method: &str) {
        if method == self.method
            && self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == self.call
        {
            drop(self.ds.lock().take());
            assert!(!self.panic, "host fault after releasing the final handle");
        }
    }
}

impl Host for ClosingHost {
    fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
        self.release("access");
        Ok(None)
    }
    fn prefixes(&self) -> Vec<(String, String)> {
        self.release("prefixes");
        Vec::new()
    }
    fn stored_query(&self, _: &str) -> Result<String> {
        self.release("stored-query");
        Ok(CLOSE_QUERY.into())
    }
    fn inference(&self) -> Option<Inference> {
        self.release("inference");
        None
    }
    fn epoch(&self) -> u64 {
        self.release("epoch");
        0
    }
    fn aggregate_errors(&self) -> crate::sparql::AggregateErrors {
        self.release("aggregate-errors");
        crate::sparql::AggregateErrors::default()
    }
}

/// Every synchronous operation that invokes a Host must defer its final close,
/// including callbacks repeated while an attachment holds the registry lock.
#[test]
fn synchronous_operations_defer_all_host_callback_kinds() {
    let mut cases = vec![
        ("list", "inference", 1),
        ("get", "inference", 1),
        ("live", "inference", 1),
        ("explain", "inference", 1),
        ("put", "inference", 1),
        ("round", "inference", 1),
        ("round", "epoch", 1),
        ("list", "aggregate-errors", 1),
    ];
    for method in ["access", "prefixes", "stored-query"] {
        cases.push(("put", method, 1));
        cases.push(("put", method, 2));
    }
    for (operation, method, call) in cases {
        let ds = Dataset::memory();
        let state = ds.inner.clone();
        let host = Arc::new(ClosingHost {
            ds: parking_lot::Mutex::new(Some(ds)),
            method,
            call,
            calls: std::sync::atomic::AtomicUsize::new(0),
            panic: false,
        });
        state.views.set_host(host.clone());
        let (done_tx, done) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            match operation {
                "list" => {
                    state.views.list(&state.store);
                }
                "get" => {
                    let _ = state.views.get(&state.store, "v");
                }
                "live" => {
                    let _ =
                        state
                            .views
                            .live(&state.store, CLOSE_QUERY, None, &LiveOptions::default());
                }
                "explain" => {
                    let _ = state.views.explain(CLOSE_QUERY, None);
                }
                "put" => {
                    let _ = state.views.put(
                        &state.store,
                        "v",
                        ViewDef {
                            stored_query: Some("q".into()),
                            ..Default::default()
                        },
                    );
                }
                "round" => {
                    state.views.round(&state.store);
                }
                _ => unreachable!(),
            }
            assert!(
                host.ds.lock().is_none(),
                "{operation}/{method}/{call} did not release the handle"
            );
            assert!(
                state.views.is_closed(),
                "{operation}/{method}/{call} did not close"
            );
            done_tx.send(()).unwrap();
        });
        done.recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|e| panic!("{operation}/{method}/{call}: {e}"));
        reader.join().unwrap();
    }
}

/// Nested operations on the same or another runtime must finish before owned
/// cleanup runs, since an outer operation can still hold a metadata lock.
#[test]
fn nested_runtime_operations_defer_close_until_the_outer_call_finishes() {
    struct NestedHost {
        target: parking_lot::Mutex<Option<Dataset>>,
        nested: Weak<crate::incr::Runtime>,
        own: Weak<DatasetState>,
        reentered: std::sync::atomic::AtomicBool,
    }
    impl Host for NestedHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            unreachable!()
        }
        fn inference(&self) -> Option<Inference> {
            if !self
                .reentered
                .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let nested = self.nested.upgrade().unwrap();
                nested.explain(CLOSE_QUERY, None).unwrap();
                assert!(!self.own.upgrade().unwrap().views.is_closed());
                assert!(!nested.is_closed());
            } else {
                drop(self.target.lock().take());
            }
            None
        }
    }
    for same in [true, false] {
        let ds = Dataset::memory();
        let state = ds.inner.clone();
        let other = (!same).then(Dataset::memory);
        let other_state = other.as_ref().map(|d| d.inner.clone());
        let nested = other_state
            .as_ref()
            .map_or_else(|| state.views.clone(), |s| s.views.clone());
        if let Some(other) = other {
            nested.set_host(Arc::new(ClosingHost {
                ds: parking_lot::Mutex::new(Some(other)),
                method: "inference",
                call: 1,
                calls: std::sync::atomic::AtomicUsize::new(0),
                panic: false,
            }));
        }
        let host = Arc::new(NestedHost {
            target: parking_lot::Mutex::new(Some(ds)),
            nested: Arc::downgrade(&nested),
            own: Arc::downgrade(&state),
            reentered: std::sync::atomic::AtomicBool::new(false),
        });
        state.views.set_host(host.clone());
        let (done_tx, done) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            state.views.list(&state.store);
            if !same {
                drop(host.target.lock().take());
            }
            assert!(state.views.is_closed());
            if let Some(other) = other_state {
                assert!(other.views.is_closed());
            }
            done_tx.send(()).unwrap();
        });
        done.recv_timeout(Duration::from_secs(2))
            .expect("nested close deadlocked");
        reader.join().unwrap();
    }
}

/// Replacing a host can destroy the last handle while the host write lock is held.
#[test]
fn replacing_a_host_defers_cleanup_from_its_destructor() {
    struct OwningHost {
        ds: Option<Dataset>,
        state: Weak<DatasetState>,
    }
    impl Host for OwningHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            unreachable!()
        }
    }
    impl Drop for OwningHost {
        fn drop(&mut self) {
            drop(self.ds.take());
            assert!(
                !self.state.upgrade().unwrap().views.is_closed(),
                "close ran inside the old host destructor"
            );
        }
    }
    let ds = Dataset::memory();
    let state = ds.inner.clone();
    state.views.set_host(Arc::new(OwningHost {
        ds: Some(ds),
        state: Arc::downgrade(&state),
    }));
    state.views.set_host(Arc::new(crate::incr::OpenHost));
    assert!(state.views.is_closed());
}

/// Panic unwinding drops registry guards before draining the owned close action.
#[test]
fn synchronous_host_panic_finishes_its_deferred_close() {
    for method in ["inference", "aggregate-errors"] {
        let ds = Dataset::memory();
        let state = ds.inner.clone();
        state.views.set_host(Arc::new(ClosingHost {
            ds: parking_lot::Mutex::new(Some(ds)),
            method,
            call: 1,
            calls: std::sync::atomic::AtomicUsize::new(0),
            panic: true,
        }));
        let (done_tx, done) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                state.views.list(&state.store);
            }));
            assert!(panic.is_err());
            assert!(state.views.is_closed());
            done_tx.send(()).unwrap();
        });
        done.recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|e| panic!("{method}: panic cleanup deadlocked: {e}"));
        reader.join().unwrap();
    }
}

/// An owner initialized before operation tracking can use views from its TLS
/// destructor. Run in a subprocess because a TLS destructor panic aborts.
#[test]
fn tls_owner_can_close_views_during_teardown() {
    const CHILD: &str = "SPARKLES_TEST_VIEWS_TLS_TEARDOWN";
    const TEST: &str = "handles::views::tests::tls_owner_can_close_views_during_teardown";
    if std::env::var(CHILD).as_deref() == Ok(TEST) {
        struct Owner(Arc<DatasetState>);
        impl Drop for Owner {
            fn drop(&mut self) {
                assert!(!self.0.views.is_closed());
                assert!(self.0.views.list(&self.0.store).is_empty());
                assert!(self.0.views.is_closed());
            }
        }
        thread_local! {
            static OWNER: std::cell::RefCell<Option<Owner>> = const { std::cell::RefCell::new(None) };
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::thread::spawn(move || {
            let ds = Dataset::open(&root).unwrap();
            // Keep existing store-access TLS alive past OWNER, while operation
            // tracking is first initialized afterward by set_host.
            drop(ds.store().snapshot());
            let state = ds.inner.clone();
            OWNER.with(|owner| *owner.borrow_mut() = Some(Owner(state.clone())));
            state.views.set_host(Arc::new(ClosingHost {
                ds: parking_lot::Mutex::new(Some(ds)),
                method: "inference",
                call: 1,
                calls: std::sync::atomic::AtomicUsize::new(0),
                panic: false,
            }));
        })
        .join()
        .unwrap();
        let _reopened = Dataset::open(dir.path()).unwrap();
        return;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, TEST)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("TLS teardown child deadlocked");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "TLS teardown child failed: {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The last handle of a dataset with running views closes it on its own thread, so
/// the directory opens again at once.
#[test]
fn a_dataset_with_views_reopens_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let q = "SELECT ?s WHERE { ?s <urn:p> ?o }";
    for i in 0..5 {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&format!("INSERT DATA {{ <urn:s{i}> <urn:p> 1 }}"))
            .unwrap();
        if i == 0 {
            ds.views().put("v", ViewDef::table(q)).unwrap();
        }
        let v = ds.views().wait_built("v", Duration::from_secs(10)).unwrap();
        assert!(v.commit.is_some());
        assert_eq!(ds.views().read("v").unwrap().rows.len(), i + 1);
    }
}

#[test]
fn branch_views_follow_main_definitions_and_keep_independent_results() {
    let main = Dataset::memory();
    main.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    let mut def = ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }");
    def.branches = vec!["main".into(), "dev*".into()];
    main.views().put("v", def.clone()).unwrap();
    main.create_branch("dev1", &Default::default()).unwrap();
    let branch = main.branch("dev1").unwrap();
    assert_eq!(branch.views().read("v").unwrap().rows.len(), 1);
    branch
        .update("INSERT DATA { <urn:new> <urn:p> 2 }")
        .unwrap();
    assert_eq!(branch.views().read("v").unwrap().rows.len(), 2);
    assert_eq!(main.views().read("v").unwrap().rows.len(), 1);
    assert!(branch.views().delete("v").is_err());
    def.query = Some("SELECT ?s WHERE { ?s <urn:p> 2 }".into());
    main.views().put("v", def).unwrap();
    assert_eq!(branch.views().read("v").unwrap().rows.len(), 1);
    main.views().delete("v").unwrap();
    assert!(branch.views().get("v").is_none());
}

#[test]
fn branch_views_share_only_the_exact_fork_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let main = Dataset::open(dir.path()).unwrap();
    main.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    let mut def = ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }");
    def.branches = vec!["*".into()];
    main.views().put("forked", def).unwrap();
    assert_eq!(main.views().read("forked").unwrap().rows.len(), 1);
    main.state().views.checkpoint(main.store());
    main.create_branch("child", &Default::default()).unwrap();
    let child = main.branch("child").unwrap();
    assert_eq!(child.views().read("forked").unwrap().rows.len(), 1);
    assert_eq!(child.state().views.stats(child.store()).loaded, 1);
    main.update("INSERT DATA { <urn:main> <urn:p> 2 }").unwrap();
    child
        .update("INSERT DATA { <urn:child> <urn:p> 3 }")
        .unwrap();
    let read = |ds: &Dataset| {
        let mut rows = ds.views().read("forked").unwrap().rows;
        rows.sort_by_key(|(r, _)| r[0].as_ref().unwrap().to_string());
        rows
    };
    assert_ne!(read(&main), read(&child));
    child.state().views.checkpoint(child.store());
    assert_eq!(read(&main).len(), 2);
}

fn branch_with_moved_view(root: &std::path::Path) -> (Dataset, Dataset) {
    let main = Dataset::open(root).unwrap();
    main.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    let mut def = ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }");
    def.branches = vec!["*".into()];
    main.views().put("moved", def).unwrap();
    main.create_branch("child", &Default::default()).unwrap();
    let child = main.branch("child").unwrap();
    child.update("INSERT DATA { <urn:c> <urn:p> 2 }").unwrap();
    assert_eq!(child.views().read("moved").unwrap().rows.len(), 2);
    (main, child)
}

#[test]
fn closing_moved_branch_views_cannot_recreate_a_deleted_branch() {
    let dir = tempfile::tempdir().unwrap();
    let (main, child) = branch_with_moved_view(dir.path());
    let root = child.store().root().unwrap().to_path_buf();
    main.delete_branch("child", true).unwrap();
    assert!(!root.exists());
    child.state().views.close(child.store());
    drop(child);
    assert!(!root.exists());
}

#[test]
fn branch_deletion_fences_inflight_view_checkpoints() {
    use std::sync::{Mutex, mpsc};
    let dir = tempfile::tempdir().unwrap();
    let (main, child) = branch_with_moved_view(dir.path());
    let root = child.store().root().unwrap().to_path_buf();
    let (entered, writing) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let timeout = Duration::from_secs(10);
    child.store().set_failpoint(
        "view-checkpoint-written",
        Some(Arc::new(move |_| {
            entered.send(()).unwrap();
            wait.lock().unwrap().recv_timeout(timeout).unwrap();
        })),
    );
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| child.state().views.checkpoint(child.store()));
        writing.recv_timeout(timeout).unwrap();
        let (done, deleted) = mpsc::channel();
        let delete = scope.spawn(move || {
            main.delete_branch("child", true).unwrap();
            done.send(()).unwrap();
        });
        let blocked = deleted.recv_timeout(Duration::from_millis(100)).is_err();
        resume.send(()).unwrap();
        writer.join().unwrap();
        delete.join().unwrap();
        assert!(blocked);
    });
    child.store().set_failpoint("view-checkpoint-written", None);
    drop(child);
    assert!(!root.exists());
}

#[test]
fn branch_views_do_not_link_a_rejected_fork_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let main = Dataset::open(dir.path()).unwrap();
    main.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    let mut def = ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }");
    def.branches = vec!["*".into()];
    main.views().put("forked", def).unwrap();
    main.views().read("forked").unwrap();
    main.state().views.checkpoint(main.store());
    let source = std::fs::read_dir(dir.path().join("views/forked/main"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut bytes = std::fs::read(&source).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&source, bytes).unwrap();
    main.create_branch("child", &Default::default()).unwrap();
    let child = main.branch("child").unwrap();
    assert_eq!(child.views().read("forked").unwrap().rows.len(), 1);
    assert_eq!(child.state().views.stats(child.store()).loaded, 0);
    assert!(
        !child
            .store()
            .root()
            .unwrap()
            .join("views/forked/main")
            .join(source.file_name().unwrap())
            .exists()
    );
}

const PAIRS: &str = "CONSTRUCT { ?s <urn:pair> ?o } WHERE { ?s <urn:p> ?o }";

/// The objects of the triples in the default graph of view `pairs`, once the graph
/// holds `n` of them. It starts the views of `ds`, which a branch opens without.
fn written(ds: &Dataset, n: usize) -> Vec<String> {
    let _ = ds.views().get("pairs");
    let graph = oxrdf::NamedNode::new_unchecked("urn:x-sparkles:view:pairs");
    let until = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let quads = ds
            .find(Some(graph.as_ref().into()), None, None, None)
            .unwrap();
        if quads.len() == n || std::time::Instant::now() >= until {
            let mut out: Vec<String> = quads.iter().map(|q| q.object.to_string()).collect();
            out.sort();
            assert_eq!(out.len(), n, "{out:?} {:?}", ds.views().get("pairs"));
            return out;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Each branch writes a graph view's output from its own data. A merge takes the data
/// and not the output, which the target's own view then writes.
#[test]
fn graph_views_write_each_branch_separately() {
    let dir = tempfile::tempdir().unwrap();
    let main = Dataset::open(dir.path()).unwrap();
    main.update("INSERT DATA { <urn:a> <urn:p> <urn:1> }")
        .unwrap();
    let mut def = ViewDef::graph(PAIRS);
    def.branches = vec!["main".into(), "dev*".into()];
    main.views().put("pairs", def).unwrap();
    // a branch cannot mark the graph, so the definition did
    assert_eq!(
        main.views().graphs().unwrap(),
        [ViewGraphInfo {
            graph: "urn:x-sparkles:view:pairs".into(),
            view: Some("pairs".into()),
            undeclassified: true,
        }]
    );
    written(&main, 1);
    main.create_branch("dev", &Default::default()).unwrap();
    main.create_branch("other", &Default::default()).unwrap();
    let dev = main.branch("dev").unwrap();
    dev.update("INSERT DATA { <urn:a> <urn:p> <urn:2> }")
        .unwrap();
    assert_eq!(written(&dev, 2), ["<urn:1>", "<urn:2>"]);
    written(&main, 1);
    // no view writes the third branch, which keeps what it was made with
    let other = main.branch("other").unwrap();
    other
        .update("INSERT DATA { <urn:a> <urn:p> <urn:3> }")
        .unwrap();
    assert!(other.views().get("pairs").is_none());
    written(&other, 1);

    // another subject than the branch changed, so that the merge has no conflict
    main.update("INSERT DATA { <urn:b> <urn:p> <urn:4> }")
        .unwrap();
    assert_eq!(written(&main, 2), ["<urn:1>", "<urn:4>"]);
    let merged = main.merge("dev", "main", &Default::default()).unwrap();
    assert!(
        matches!(merged, crate::branch::MergeOutcome::Merged(_)),
        "{merged:?}"
    );
    assert_eq!(written(&main, 3), ["<urn:1>", "<urn:2>", "<urn:4>"]);

    main.views().delete_with("pairs", true).unwrap();
    for ds in [&main, &dev, &other] {
        written(ds, 0);
    }
    assert!(main.views().graphs().unwrap()[0].undeclassified);
    assert!(
        main.views()
            .declassify_graph("urn:x-sparkles:view:pairs")
            .unwrap()
    );
    assert!(main.views().graphs().unwrap().is_empty());
}

/// Changes of the whole dataset stop at the graph of a view, and an in-memory dataset
/// reserves it too.
#[test]
fn whole_dataset_changes_keep_a_view_graph() {
    let ds = Dataset::memory();
    ds.update("INSERT DATA { <urn:a> <urn:p> <urn:1> . GRAPH <urn:g> { <urn:b> <urn:q> 1 } }")
        .unwrap();
    ds.views().put("pairs", ViewDef::graph(PAIRS)).unwrap();
    written(&ds, 1);
    for u in ["CLEAR ALL", "DROP NAMED", "CLEAR NAMED"] {
        assert_eq!(ds.update(u).unwrap_err().code(), "view-graph", "{u}");
    }
    assert_eq!(ds.len(), 3);
    ds.update("CLEAR DEFAULT").unwrap();
    written(&ds, 0);
}

/// A dataset that is opened again enforces its persisted views from its first write on,
/// with nothing that starts the views before it, whether the view has a checkpoint at the
/// head, is behind it or has none.
#[test]
fn an_opened_dataset_enforces_its_views_at_once() {
    use crate::incr::{Maintenance, OnFailure, ViewState};
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Left {
        AtTheHead,
        Behind,
        WithoutCheckpoint,
    }
    let q = "SELECT ?s ?v WHERE { ?s <urn:v> ?v }";
    let data = |from: usize, n: usize| {
        let rows: String = (from..from + n)
            .map(|i| format!("<urn:s{i}> <urn:v> \"value {i}\" . "))
            .collect();
        format!("INSERT DATA {{ {rows} }}")
    };
    for left in [Left::AtTheHead, Left::Behind, Left::WithoutCheckpoint] {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&data(0, 20)).unwrap();
        let def = ViewDef {
            maintenance: Maintenance::Commit,
            on_failure: Some(OnFailure::Reject),
            memory_bytes: 1 << 20,
            ..ViewDef::table(q)
        };
        ds.views().put("guard", def).unwrap();
        ds.views()
            .wait_built("guard", Duration::from_secs(10))
            .unwrap();
        drop(ds);
        if left == Left::Behind {
            // commits that no runtime of the views sees
            let s = crate::store::Store::open(dir.path(), Default::default()).unwrap();
            for n in 0..3 {
                let options = Default::default();
                crate::sparql::update::update(&s, &data(100 + n, 1), &options).unwrap();
            }
        }
        if left == Left::WithoutCheckpoint {
            let mut removed = 0;
            for entry in walk(dir.path()) {
                let name = entry.file_name().unwrap().to_string_lossy().into_owned();
                if name.starts_with("state-") {
                    std::fs::remove_file(&entry).unwrap();
                    removed += 1;
                }
            }
            assert!(removed > 0, "the view had a checkpoint");
        }
        let ds = Dataset::open(dir.path()).unwrap();
        let head = ds.store().snapshot().commit;
        let refused = ds.update(&data(1000, 20_000)).unwrap_err();
        assert_eq!(refused.code(), "view-maintenance", "{left:?}: {refused}");
        assert!(refused.to_string().contains("\"guard\""), "{refused}");
        assert_eq!(ds.store().snapshot().commit, head);
        ds.update(&data(500, 1)).unwrap();
        let rows = ds.views().read("guard").unwrap();
        assert_eq!(rows.commit, head + 1);
        let want = if left == Left::Behind { 24 } else { 21 };
        assert_eq!(rows.rows.len(), want, "{left:?}");
        assert_eq!(ds.views().get("guard").unwrap().state, ViewState::Current);
    }
}

/// The files below `dir`.
fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// A server that opens the dataset installs its host first. Nothing is evaluated for it
/// before that, and the views hold once it has prepared them.
#[test]
fn a_deferred_dataset_waits_for_its_host() {
    use crate::incr::{Maintenance, ViewState};
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let def = ViewDef {
        maintenance: Maintenance::Commit,
        ..ViewDef::table("SELECT ?s WHERE { ?s ?p ?o }")
    };
    ds.views().put("v", def).unwrap();
    ds.views().wait_built("v", Duration::from_secs(10)).unwrap();
    drop(ds);
    let options = crate::DatasetOptions {
        defer_views: true,
        ..Default::default()
    };
    let ds = Dataset::open_with(dir.path(), options).unwrap();
    assert!(!ds.inner.views.has_host());
    assert!(ds.inner.views_worker.get().is_none());
    ds.prepare_views();
    ds.update("INSERT DATA { <urn:a> <urn:p> 1 }").unwrap();
    assert_eq!(ds.views().get("v").unwrap().state, ViewState::Current);
}

/// An in-memory branch is in the cache before its views are prepared, since its creation
/// holds locks that an evaluation must not wait under. A lookup meanwhile waits for the
/// views, and creating a branch from it does not.
#[test]
fn a_new_memory_branch_is_handed_out_with_its_views() {
    use crate::branch::BranchOptions;
    use crate::incr::{Maintenance, OnFailure, ViewState};
    use std::sync::mpsc;
    const WAIT: Duration = Duration::from_secs(20);
    let data = |from: usize, n: usize| {
        let rows: String = (from..from + n)
            .map(|i| format!("<urn:s{i}> <urn:v> \"value {i}\" . "))
            .collect();
        format!("INSERT DATA {{ {rows} }}")
    };
    let ds = Dataset::memory();
    ds.update(&data(0, 5)).unwrap();
    let def = ViewDef {
        maintenance: Maintenance::Commit,
        on_failure: Some(OnFailure::Reject),
        memory_bytes: 1 << 20,
        branches: vec!["*".into()],
        ..ViewDef::table("SELECT ?s ?v WHERE { ?s <urn:v> ?v }")
    };
    ds.views().put("guard", def).unwrap();
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    *ds.state().before_branch_views.lock() = Some(Box::new(move || {
        entered_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(WAIT);
    }));
    let creator = {
        let ds = ds.clone();
        std::thread::spawn(move || ds.create_branch("dev", &BranchOptions::default()).unwrap())
    };
    entered.recv_timeout(WAIT).unwrap();
    // the creation is at the views of the branch, which other threads can look up
    let (found_tx, found) = mpsc::channel();
    let lookups: Vec<_> = [false, true]
        .into_iter()
        .map(|cached| {
            let (ds, found) = (ds.clone(), found_tx.clone());
            std::thread::spawn(move || {
                let dev = if cached {
                    ds.cached_branch("dev").unwrap().unwrap()
                } else {
                    ds.branch("dev").unwrap()
                };
                found.send(dev).unwrap();
            })
        })
        .collect();
    let (forked_tx, forked) = mpsc::channel();
    let forker = {
        let ds = ds.clone();
        std::thread::spawn(move || {
            let from_dev = BranchOptions {
                from: "dev".into(),
                ..Default::default()
            };
            ds.create_branch("child", &from_dev).unwrap();
            forked_tx.send(()).unwrap();
        })
    };
    forked
        .recv_timeout(WAIT)
        .expect("a branch creation does not wait for the views of its source");
    let early = found.recv_timeout(Duration::from_millis(200));
    release.send(()).unwrap();
    assert!(
        matches!(early, Err(mpsc::RecvTimeoutError::Timeout)),
        "a lookup returned the branch before its views were prepared"
    );
    for _ in 0..2 {
        let dev = found.recv_timeout(WAIT).unwrap();
        let refused = dev.update(&data(100, 20_000)).unwrap_err();
        assert_eq!(refused.code(), "view-maintenance", "{refused}");
    }
    creator.join().unwrap();
    forker.join().unwrap();
    for lookup in lookups {
        lookup.join().unwrap();
    }
    for name in ["dev", "child"] {
        let branch = ds.branch(name).unwrap();
        branch.update(&data(50, 1)).unwrap();
        let view = branch.views().get("guard").unwrap();
        assert_eq!((view.state, view.rows), (ViewState::Current, 6), "{name}");
    }
}

/// Memory that the preparation of a branch's views returns can call a waiter of the pool
/// back on the same thread. A callback that looks the branch up gets it once the
/// preparation has ended, instead of waiting for the thread it runs on.
#[test]
fn a_pool_waiter_can_look_up_the_branch_whose_views_are_prepared() {
    use crate::incr::Maintenance;
    use crate::sparql::pool::QueryPool;
    use std::sync::mpsc;
    const WAIT: Duration = Duration::from_secs(20);
    let pool = QueryPool::new(128 << 20);
    let options = crate::DatasetOptions {
        pool: Some(pool.clone()),
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open_with(dir.path(), options.clone()).unwrap();
    ds.update("INSERT DATA { <urn:a> <urn:p> 1 }").unwrap();
    let def = ViewDef {
        maintenance: Maintenance::Commit,
        branches: vec!["*".into()],
        ..ViewDef::table("SELECT ?s WHERE { ?s ?p ?o }")
    };
    ds.views().put("v", def).unwrap();
    ds.create_branch("dev", &Default::default()).unwrap();
    drop(ds);

    let ds = Dataset::open_with(dir.path(), options).unwrap();
    // The waiter needs more than is free, and the return of the grant wakes it.
    let need = 16u64 << 20;
    let grant = pool.try_grant(2 * need).unwrap();
    let filler = pool
        .try_grant(pool.capacity() - pool.granted() - need / 2)
        .unwrap();
    let (found_tx, found) = mpsc::channel();
    let reader = ds.clone();
    let called = std::sync::atomic::AtomicBool::new(false);
    let ticket = pool.enter(
        need,
        Some(Arc::new(move || {
            if called.swap(true, std::sync::atomic::Ordering::AcqRel) {
                return;
            }
            reader.branch("dev").unwrap();
            found_tx.send(()).unwrap();
        })),
    );
    let (inside_tx, inside) = mpsc::channel();
    *ds.state().before_branch_views.lock() = Some(Box::new(move || {
        drop(grant);
        inside_tx.send(()).unwrap();
    }));
    let (opened_tx, opened) = mpsc::channel();
    let opener = {
        let ds = ds.clone();
        std::thread::spawn(move || {
            ds.branch("dev").unwrap();
            opened_tx.send(()).unwrap();
        })
    };
    inside
        .recv_timeout(WAIT)
        .expect("the callback does not run inside the preparation");
    opened.recv_timeout(WAIT).expect("the lookup returns");
    found.recv_timeout(WAIT).expect("the waiter is called back");
    opener.join().unwrap();
    drop((ticket, filler));
}
