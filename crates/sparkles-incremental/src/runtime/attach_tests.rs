use super::*;
use sparkles_core::store::StoreOptions;

struct Rdfs(Mutex<Option<Inference>>);
impl Host for Rdfs {
    fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
        Ok(None)
    }
    fn stored_query(&self, _: &str) -> Result<String> {
        Err(Error::NotFound("none".into()))
    }
    fn inference(&self) -> Option<Inference> {
        self.0.lock().clone()
    }
}

/// The boundary of a switch covers the commit of a pass that finished while the
/// switch waited for its circuit's lock, before the pass reported it.
#[test]
fn the_switch_boundary_covers_a_pass_in_flight() {
    use sparkles_core::sparql::rdfs::{RdfsOnRead, SchemaSource};
    let s = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(Rdfs(Mutex::new(None)));
    rt.set_host(host.clone());
    let _l = rt
        .live(
            &s,
            "SELECT ?s WHERE { ?s ?p ?o }",
            None,
            &LiveOptions::default(),
        )
        .unwrap();
    // a pass moved the circuit to commit 7 and has not reported it yet
    let cell = rt.reg.lock().cells.values().next().unwrap().clone();
    cell.state.lock().circuit.applied = 7;
    assert!(rt.seen.load(Ordering::Acquire) < 7);
    *host.0.lock() = Inference::new(
        Some(Arc::new(RdfsOnRead::new(SchemaSource::Graph(None)))),
        Vec::new(),
    );
    rt.sync_mode_nonblocking();
    assert_eq!(rt.switched.load(Ordering::Acquire), 7);
}

/// Planning asks for a view's reading without waiting for another view's pass: a
/// change of the dataset's reading is not applied to the circuits there, and a
/// registry held past the query's deadline gives no answer.
#[test]
fn the_planning_reading_waits_for_no_pass() {
    use sparkles_core::sparql::AggregateErrors;
    use std::time::{Duration, Instant};
    struct Reading(Mutex<AggregateErrors>);
    impl Host for Reading {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            Err(Error::NotFound("none".into()))
        }
        fn aggregate_errors(&self) -> AggregateErrors {
            *self.0.lock()
        }
    }
    let s = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(Reading(Mutex::new(AggregateErrors::Jena)));
    rt.set_host(host.clone());
    for (name, q) in [
        ("a", "SELECT (MIN(?o) AS ?m) WHERE { ?s ?p ?o }"),
        ("b", "SELECT ?s WHERE { ?s ?p ?o }"),
    ] {
        rt.put(&s, name, crate::views::ViewDef::table(q)).unwrap();
    }
    rt.round(&s);
    assert_eq!(rt.view_reading("a", None), Some(AggregateErrors::Jena));
    // a pass of b holds its state while the dataset's reading changes
    let b = rt.reg.lock().views.get("b").unwrap().cell.clone().unwrap();
    let pass = b.state.lock();
    *host.0.lock() = AggregateErrors::Sparkles;
    rt.refresh_mode();
    let ask = |deadline: Duration| {
        let rt = rt.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            tx.send(rt.view_reading("a", Some(Instant::now() + deadline)))
                .unwrap();
        });
        rx.recv_timeout(Duration::from_secs(2))
            .expect("the planning reading waited past its deadline")
    };
    assert_eq!(
        ask(Duration::from_millis(10)),
        Some(AggregateErrors::Sparkles)
    );
    assert_eq!(rt.view_reading("missing", None), None);
    // a registry held past the deadline gives no answer by the deadline
    let reg = rt.reg.lock();
    assert_eq!(ask(Duration::from_millis(10)), None);
    drop(reg);
    drop(pass);
}

/// A read compares its reading with the circuit whose rows it returns. A switch of
/// the dataset's reading can rebuild a view between the read's copy of the
/// registry's reading and its lock of the view's state, which leaves the registry's
/// copy naming the old reading while the circuit holds rows of the new one. A read
/// that asks for the old reading then evaluates the view's query under it.
#[test]
fn a_read_compares_its_reading_with_the_circuit() {
    use sparkles_core::sparql::AggregateErrors;
    use sparkles_core::sparql::viewsvc::ViewRead;
    let s = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(
        &s,
        "INSERT DATA { <urn:a> <urn:g> \"x\" ; <urn:v> 1 . <urn:b> <urn:g> \"x\" }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    rt.put(
        &s,
        "m",
        crate::views::ViewDef::table(
            "SELECT (MIN(?v) AS ?m) WHERE { ?s <urn:g> ?g OPTIONAL { ?s <urn:v> ?v } }",
        ),
    )
    .unwrap();
    rt.round(&s);
    let snap = s.snapshot();
    let read = |m: Option<AggregateErrors>| {
        let r = rt
            .read(&ViewRead {
                name: "m",
                at: snap.commit,
                snap: Some(&snap),
                allow_stale: false,
                caller: None,
                deadline: None,
                aggregate_errors: m,
                memory_parent: None,
                memory_pool: None,
                max_memory_bytes: None,
            })
            .unwrap();
        let cells: Vec<String> = r
            .rows
            .iter()
            .map(|(row, _)| row[0].as_ref().map_or("UNDEF".into(), |t| t.to_string()))
            .collect();
        (cells, r.evaluated_under)
    };
    assert_eq!(
        read(Some(AggregateErrors::Jena)),
        (vec!["UNDEF".into()], None)
    );
    // the circuit as a switch to sparkles rebuilt it, while the registry still
    // names jena
    let cell = rt.reg.lock().cells.values().next().unwrap().clone();
    {
        let mut st = cell.state.lock();
        let mut c = st.fresh(None).unwrap();
        c.aggregate_errors = Some(AggregateErrors::Sparkles);
        c.build(snap.clone(), &Control::none()).unwrap();
        st.circuit = c;
    }
    assert_eq!(rt.reg.lock().aggregate_errors, AggregateErrors::Jena);
    let one = "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>".to_string();
    assert_eq!(read(None), (vec![one], None));
    assert_eq!(
        read(Some(AggregateErrors::Jena)),
        (vec!["UNDEF".into()], Some(AggregateErrors::Jena))
    );
}

struct ModeHost {
    errors: Mutex<sparkles_core::sparql::AggregateErrors>,
    inference: Mutex<Option<Inference>>,
}

impl Host for ModeHost {
    fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
        Ok(None)
    }
    fn stored_query(&self, _: &str) -> Result<String> {
        Err(Error::NotFound("none".into()))
    }
    fn inference(&self) -> Option<Inference> {
        self.inference.lock().clone()
    }
    fn aggregate_errors(&self) -> sparkles_core::sparql::AggregateErrors {
        *self.errors.lock()
    }
}

fn read_cells(rt: &Runtime, snap: &Arc<sparkles_core::store::Snapshot>, name: &str) -> Vec<String> {
    let mut cells: Vec<String> = rt
        .read(&ViewRead {
            name,
            at: snap.commit,
            snap: Some(snap),
            allow_stale: false,
            caller: None,
            deadline: Some(Instant::now() + Duration::from_secs(5)),
            aggregate_errors: None,
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        })
        .unwrap()
        .rows
        .into_iter()
        .map(|(row, _)| row[0].as_ref().map_or("UNDEF".into(), |t| t.to_string()))
        .collect();
    cells.sort();
    cells
}

/// A view read after a change of aggregate-error reading or inference honors its
/// deadline and cancellation while the worker is stuck inside a slow pass of an
/// unrelated view, never hangs or returns old-mode rows, and succeeds once the
/// slow pass finishes and the switch completes (item 1101).
#[test]
fn a_read_honors_deadline_and_cancel_during_worker_slow_pass_on_mode_change() {
    use sparkles_core::sparql::AggregateErrors;
    use sparkles_core::sparql::rdfs::{RdfsOnRead, SchemaSource};

    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    sparkles_core::sparql::update::update(
        &s,
        "INSERT DATA { \
                <urn:a> <urn:g> \"x\" ; <urn:v> 1 . \
                <urn:b> <urn:g> \"x\" . \
                <urn:Student> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Person> . \
                <urn:alice> a <urn:Student> . \
                <urn:other0> <urn:other> 0 \
            }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();

    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(ModeHost {
        errors: Mutex::new(AggregateErrors::Jena),
        inference: Mutex::new(None),
    });
    rt.set_host(host.clone());
    rt.put(
        &s,
        "agg",
        ViewDef::table("SELECT (MIN(?v) AS ?m) WHERE { ?s <urn:g> ?g OPTIONAL { ?s <urn:v> ?v } }"),
    )
    .unwrap();
    rt.put(
        &s,
        "people",
        ViewDef::table("SELECT ?x WHERE { ?x a <urn:Person> }"),
    )
    .unwrap();
    rt.put(
        &s,
        "slow",
        ViewDef::table("SELECT ?s WHERE { ?s <urn:other> ?o }"),
    )
    .unwrap();

    let worker_store = s.clone();
    let worker = rt
        .spawn_worker("test-views-1101".into(), s.subscribe_commits(), move || {
            Some(worker_store.clone())
        })
        .unwrap();
    for name in ["agg", "people", "slow"] {
        assert_eq!(
            rt.wait_built(name, Duration::from_secs(5)).unwrap().state,
            ViewState::Current
        );
    }
    let snap = s.snapshot();
    assert_eq!(read_cells(&rt, &snap, "agg"), vec!["UNDEF".to_string()]);
    assert!(read_cells(&rt, &snap, "people").is_empty());

    for (step, target_view, trigger_change) in [
        (
            1usize,
            "agg",
            Box::new(|host: &ModeHost| {
                *host.errors.lock() = AggregateErrors::Sparkles;
            }) as Box<dyn Fn(&ModeHost)>,
        ),
        (
            2usize,
            "people",
            Box::new(|host: &ModeHost| {
                *host.inference.lock() = Inference::new(
                    Some(Arc::new(RdfsOnRead::new(SchemaSource::Graph(None)))),
                    Vec::new(),
                );
            }) as Box<dyn Fn(&ModeHost)>,
        ),
    ] {
        // Deterministically pause the worker inside `slow`'s pass while it holds
        // `slow`'s state lock (and does not hold the registry lock). Checking
        // `slow_cell.state.try_lock().is_none()` ensures the failpoint fires on
        // `slow`'s changed pass rather than an earlier cell's skipped pass.
        let slow_cell = rt
            .reg
            .lock()
            .views
            .get("slow")
            .unwrap()
            .cell
            .clone()
            .unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let armed = Arc::new(AtomicBool::new(true));
        let release_rx = Mutex::new(release_rx);
        s.set_failpoint(
            "view-pass-applied",
            Some(Arc::new(move |_| {
                if slow_cell.state.try_lock().is_none() && armed.swap(false, Ordering::AcqRel) {
                    entered_tx.send(()).unwrap();
                    let _ = release_rx.lock().recv_timeout(Duration::from_secs(10));
                }
            })),
        );
        sparkles_core::sparql::update::update(
            &s,
            &format!("INSERT DATA {{ <urn:other{step}> <urn:other> {step} }}"),
            &sparkles_core::sparql::QueryOptions::default(),
        )
        .unwrap();
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker did not enter slow pass");

        // Change the dataset mode while the worker is paused inside `slow`'s pass.
        trigger_change(&host);
        rt.mode_changed();
        let snap = s.snapshot();

        // Non-blocking metadata/planning operations return promptly and never report
        // the old mode as current. For the busy lagging `slow` view, metadata omits
        // the obsolete plan and row count rather than mixing target mode with old plan.
        let info = rt.get(&s, target_view).unwrap();
        assert_eq!(info.state, ViewState::Building, "step {step}: {info:?}");
        assert_eq!(info.commit, None);
        assert_eq!(info.rows, 0);
        let slow_info = rt.get(&s, "slow").unwrap();
        assert_eq!(slow_info.state, ViewState::Building);
        assert_eq!(slow_info.commit, None);
        assert!(slow_info.plan.is_none());
        assert_eq!(slow_info.rows, 0);
        if step == 2 {
            assert_eq!(slow_info.evaluation, Some(crate::ops::Mode::Recompute));
            assert!(slow_info.evaluation_reason.is_some());
        }
        assert!(!rt.list(&s).is_empty(), "list must not block on slow pass");
        let wait_t0 = Instant::now();
        let waited = rt
            .wait_built(target_view, Duration::from_millis(30))
            .unwrap();
        assert_eq!(waited.state, ViewState::Building);
        assert!(wait_t0.elapsed() < Duration::from_secs(2));

        // A missing view fails immediately rather than waiting for the mode switch.
        let missing_err = rt
            .read(&ViewRead {
                name: "missing",
                at: snap.commit,
                snap: Some(&snap),
                allow_stale: false,
                caller: None,
                deadline: Some(Instant::now() + Duration::from_secs(5)),
                aggregate_errors: None,
                memory_parent: None,
                memory_pool: None,
                max_memory_bytes: None,
            })
            .err()
            .unwrap();
        assert_eq!(missing_err.code(), "view-not-found");

        // Reads with a short deadline return Timeout promptly for both strict and
        // allow_stale reads without returning stale old-mode rows.
        for allow_stale in [false, true] {
            let t0 = Instant::now();
            let res = rt.read(&ViewRead {
                name: target_view,
                at: snap.commit,
                snap: Some(&snap),
                allow_stale,
                caller: None,
                deadline: Some(Instant::now() + Duration::from_millis(40)),
                aggregate_errors: None,
                memory_parent: None,
                memory_pool: None,
                max_memory_bytes: None,
            });
            assert!(
                matches!(res, Err(Error::Timeout)),
                "step {step} allow_stale={allow_stale}: expected Timeout, got {:?}",
                res.err()
            );
            assert!(
                t0.elapsed() < Duration::from_secs(2),
                "read exceeded deadline while another view's pass was running"
            );
        }

        // A streaming open_view with cancellation returns Cancelled promptly.
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = cancel.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let reader_rt = rt.clone();
        let reader_snap = snap.clone();
        let reader_view = target_view.to_string();
        let reader = std::thread::spawn(move || {
            let open = ViewOpen {
                read: ViewRead {
                    name: &reader_view,
                    at: reader_snap.commit,
                    snap: Some(&reader_snap),
                    allow_stale: true,
                    caller: None,
                    deadline: Some(Instant::now() + Duration::from_secs(10)),
                    aggregate_errors: None,
                    memory_parent: None,
                    memory_pool: None,
                    max_memory_bytes: None,
                },
            };
            let sent = std::cell::Cell::new(false);
            let got = reader_rt.open_view(
                &open,
                &|| {
                    if !sent.replace(true) {
                        started_tx.send(()).unwrap();
                    }
                    if cancel_flag.load(Ordering::Relaxed) {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
                &mut |_| Ok(()),
            );
            done_tx.send(matches!(got, Err(Error::Cancelled))).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(
            done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "step {step}: open_view must return Cancelled promptly"
        );
        reader.join().unwrap();

        // Release `slow`'s pass and verify subsequent reads succeed in the new mode.
        s.set_failpoint("view-pass-applied", None);
        release_tx.send(()).unwrap();
        rt.kick();

        let expected = if step == 1 {
            vec!["\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>".to_string()]
        } else {
            vec!["<urn:alice>".to_string()]
        };
        assert_eq!(read_cells(&rt, &snap, target_view), expected);
        assert_eq!(read_cells(&rt, &snap, "slow").len(), step + 1);
    }

    rt.close(&s);
    worker.join().unwrap();
}

/// When one circuit's state lock is held outside the worker across a mode change,
/// the worker switches and rebuilds unrelated idle views first without holding the
/// registry lock, while reads of the busy view honor their deadline and cancel and
/// succeed once the busy pass ends (item 1101).
#[test]
fn an_unrelated_busy_view_does_not_block_switching_other_views_on_mode_change() {
    use sparkles_core::sparql::AggregateErrors;

    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    sparkles_core::sparql::update::update(
        &s,
        "INSERT DATA { <urn:a> <urn:g> \"x\" ; <urn:v> 1 . <urn:b> <urn:g> \"x\" . \
             <urn:c> <urn:h> \"y\" ; <urn:w> 2 . <urn:d> <urn:h> \"y\" }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();

    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(ModeHost {
        errors: Mutex::new(AggregateErrors::Jena),
        inference: Mutex::new(None),
    });
    rt.set_host(host.clone());
    rt.put(
        &s,
        "fast",
        ViewDef::table("SELECT (MIN(?v) AS ?m) WHERE { ?s <urn:g> ?g OPTIONAL { ?s <urn:v> ?v } }"),
    )
    .unwrap();
    rt.put(
        &s,
        "busy",
        ViewDef::table("SELECT (MIN(?w) AS ?m) WHERE { ?s <urn:h> ?h OPTIONAL { ?s <urn:w> ?w } }"),
    )
    .unwrap();

    let worker_store = s.clone();
    let worker = rt
        .spawn_worker("test-busy-1101".into(), s.subscribe_commits(), move || {
            Some(worker_store.clone())
        })
        .unwrap();
    for name in ["fast", "busy"] {
        assert_eq!(
            rt.wait_built(name, Duration::from_secs(5)).unwrap().state,
            ViewState::Current
        );
    }
    rt.settle(Duration::from_secs(5));

    // Hold `busy`'s state lock, start a round that explicitly captures the old mode
    // (`Jena`) and parks waiting on `busy` in Pass 2, then toggle to `Sparkles`.
    let busy_cell = rt
        .reg
        .lock()
        .views
        .get("busy")
        .unwrap()
        .cell
        .clone()
        .unwrap();
    let busy_guard = busy_cell.state.lock();
    let waits_before = rt.busy_waits.load(Ordering::Acquire);
    rt.kick();
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while rt.busy_waits.load(Ordering::Acquire) == waits_before {
        assert!(
            Instant::now() < wait_deadline,
            "worker did not enter Pass 2 waiting on busy under the old mode"
        );
        std::thread::yield_now();
    }
    *host.errors.lock() = AggregateErrors::Sparkles;
    rt.mode_changed();

    let snap = s.snapshot();
    // The worker rotates out of the old-mode Pass-2 wait and switches/rebuilds
    // `fast` in Pass 1 without waiting for `busy`.
    assert_eq!(
        read_cells(&rt, &snap, "fast"),
        vec!["\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>".to_string()]
    );

    // Lagging metadata for `busy` omits the stale plan and row count while building.
    let busy_info = rt.get(&s, "busy").unwrap();
    assert_eq!(busy_info.state, ViewState::Building);
    assert_eq!(busy_info.commit, None);
    assert!(busy_info.plan.is_none());
    assert_eq!(busy_info.rows, 0);

    // `busy` itself honors deadline and cancellation promptly.
    let busy_err = rt.read(&ViewRead {
        name: "busy",
        at: snap.commit,
        snap: Some(&snap),
        allow_stale: false,
        caller: None,
        deadline: Some(Instant::now() + Duration::from_millis(40)),
        aggregate_errors: None,
        memory_parent: None,
        memory_pool: None,
        max_memory_bytes: None,
    });
    assert!(matches!(busy_err, Err(Error::Timeout)));

    let cancel = Arc::new(AtomicBool::new(true));
    let open_busy = ViewOpen {
        read: ViewRead {
            name: "busy",
            at: snap.commit,
            snap: Some(&snap),
            allow_stale: true,
            caller: None,
            deadline: Some(Instant::now() + Duration::from_secs(5)),
            aggregate_errors: None,
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        },
    };
    let cancelled = rt.open_view(
        &open_busy,
        &|| {
            if cancel.load(Ordering::Relaxed) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        },
        &mut |_| Ok(()),
    );
    assert!(matches!(cancelled, Err(Error::Cancelled)));

    // Releasing `busy` lets the worker finish switching and rebuilding it.
    drop(busy_guard);
    assert_eq!(
        read_cells(&rt, &snap, "busy"),
        vec!["\"2\"^^<http://www.w3.org/2001/XMLSchema#integer>".to_string()]
    );

    rt.close(&s);
    worker.join().unwrap();
}

#[test]
fn pass_two_detects_equal_schema_replacement() {
    check_pass_two_rotation(false);
}

#[test]
fn pass_two_rechecks_mode_after_acquiring_busy_cell() {
    check_pass_two_rotation(true);
}

#[test]
fn pass_two_samples_host_outside_state_during_catalog_attach() {
    use sparkles_core::sparql::AggregateErrors;
    use std::sync::mpsc::channel;

    struct InspectingHost {
        probe: TestHook,
    }

    impl Host for InspectingHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            Err(Error::NotFound("none".into()))
        }
        fn aggregate_errors(&self) -> AggregateErrors {
            (self.probe)();
            AggregateErrors::Jena
        }
    }

    let store = Arc::new(Store::in_memory(StoreOptions::default()));
    let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    let def = ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }");
    rt.put(&store, "busy", def.clone()).unwrap();
    rt.round(&store);
    let busy = rt.reg.lock().view("busy").unwrap().cell.clone().unwrap();
    let armed = Arc::new(AtomicBool::new(false));
    let probe = armed.clone();
    let probe_cell = Arc::downgrade(&busy);
    let probe_runtime = Arc::downgrade(&rt);
    let probe_store = store.clone();
    rt.set_host(Arc::new(InspectingHost {
        probe: Arc::new(move || {
            if probe.swap(false, Ordering::AcqRel) {
                // Bound the failure on the old lock order so the catalog and the
                // worker can unwind instead of leaving the test deadlocked.
                let cell = probe_cell.upgrade().unwrap();
                let state = cell.state.try_lock_for(Duration::from_secs(1));
                assert!(state.is_some(), "host callback ran under circuit state");
                drop(state);
                assert_eq!(
                    probe_runtime
                        .upgrade()
                        .unwrap()
                        .stats(&probe_store)
                        .circuits,
                    1
                );
            }
        }),
    }));

    let (locked, at_lock) = channel();
    let (attaching, at_attach) = channel();
    let at_attach = Mutex::new(at_attach);
    *rt.busy_locked_hook.lock() = Some(Arc::new(move || {
        locked.send(()).unwrap();
        at_attach
            .lock()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        armed.store(true, Ordering::Release);
    }));
    std::thread::scope(|scope| {
        let guard = busy.state.lock();
        let waits = rt.busy_waits.load(Ordering::Acquire);
        let round = scope.spawn(|| rt.round(&store));
        let until = Instant::now() + Duration::from_secs(5);
        while rt.busy_waits.load(Ordering::Acquire) == waits {
            assert!(Instant::now() < until, "round did not reach Pass 2");
            std::thread::yield_now();
        }
        drop(guard);
        at_lock.recv_timeout(Duration::from_secs(5)).unwrap();
        let catalog = scope.spawn(|| {
            let mut deferred = DeferredDrops::default();
            let mut reg = rt.reg.lock();
            reg.views
                .insert("alias".into(), ViewEntry::new("alias", def, None));
            attaching.send(()).unwrap();
            rt.attach(&store, &mut reg, "alias", &mut deferred.retired)
                .unwrap();
        });
        catalog.join().unwrap();
        round.join().unwrap();
    });
}

fn check_pass_two_rotation(acquired: bool) {
    use sparkles_core::sparql::AggregateErrors;
    use sparkles_core::sparql::rdfs::{RdfsOnRead, SchemaSource};

    let store = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
    let new_inference = || {
        Inference::new(
            Some(Arc::new(RdfsOnRead::new(SchemaSource::Graph(None)))),
            vec![],
        )
    };
    let host = Arc::new(ModeHost {
        errors: Mutex::new(AggregateErrors::Jena),
        inference: Mutex::new(new_inference()),
    });
    rt.set_host(host.clone());
    rt.put(
        &store,
        "busy",
        ViewDef::table("SELECT ?s WHERE { ?s <urn:b> ?o }"),
    )
    .unwrap();
    rt.put(
        &store,
        "idle",
        ViewDef::table("SELECT ?s WHERE { ?s <urn:i> ?o }"),
    )
    .unwrap();
    rt.round(&store);
    let cell = |name| rt.reg.lock().view(name).unwrap().cell.clone().unwrap();
    let busy = cell("busy");
    let idle = cell("idle");
    let generation = rt.mode_gen.load(Ordering::Acquire);
    let passes = busy.info.lock().passes;

    let (locked, at_lock) = std::sync::mpsc::channel();
    let (resume, resumed) = std::sync::mpsc::channel();
    if acquired {
        let resumed = Mutex::new(resumed);
        *rt.busy_locked_hook.lock() = Some(Arc::new(move || {
            locked.send(()).unwrap();
            resumed.lock().recv_timeout(Duration::from_secs(5)).unwrap();
        }));
    }
    let (done, completed) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let guard = busy.state.lock();
        let waits = rt.busy_waits.load(Ordering::Acquire);
        rt.rebuild("busy").unwrap();
        let round = scope.spawn(|| {
            rt.round(&store);
            done.send(()).unwrap();
        });
        let until = Instant::now() + Duration::from_secs(5);
        while rt.busy_waits.load(Ordering::Acquire) == waits {
            assert!(Instant::now() < until, "round did not reach Pass 2");
            std::thread::yield_now();
        }

        if acquired {
            drop(guard);
            at_lock.recv_timeout(Duration::from_secs(5)).unwrap();
            // No other caller records this mode. The probe before the timed
            // acquisition saw Jena, and the probe after it must see Sparkles.
            *host.errors.lock() = AggregateErrors::Sparkles;
            resume.send(()).unwrap();
            completed.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(busy.info.lock().passes, passes);
        } else {
            // The checkpoint key is unchanged, but this is a new RDFS setting.
            *host.inference.lock() = new_inference();
            let rotated = completed.recv_timeout(Duration::from_secs(2));
            let next_passes = idle.info.lock().passes;
            drop(guard);
            rotated.expect("equal-schema replacement did not rotate Pass 2");
            assert_eq!(next_passes, 1);
        }
        round.join().unwrap();
    });

    assert_eq!(rt.mode_gen.load(Ordering::Acquire), generation);
    rt.round(&store);
    assert_eq!(idle.info.lock().mode_gen, generation + 1);
    assert_eq!(busy.info.lock().passes, passes + 1);
}

/// Releasing replaced operators and detached budget leases before running the
/// replacement build lets both a worker round and a `live()` join succeed under a
/// tight shared `QueryPool` (Sol r1 P1).
#[test]
fn mode_switch_releases_old_circuit_and_retired_credit_before_rebuild_in_round_and_live() {
    use sparkles_core::sparql::AggregateErrors;

    use std::fmt::Write;

    let s = Store::in_memory(StoreOptions::default());
    // The DISTINCT decimal aggregate keeps a large operator state and a tiny
    // result. The switch must detach more than the 1 MiB live-credit slack.
    for batch in 0..18 {
        let mut insert = String::from("INSERT DATA { <urn:g> <urn:o> ");
        for i in 0..1500 {
            if i > 0 {
                insert.push_str(", ");
            }
            write!(insert, "{}.0", batch * 1500 + i).unwrap();
        }
        insert.push_str(" }");
        sparkles_core::sparql::update::update(
            &s,
            &insert,
            &sparkles_core::sparql::QueryOptions::default(),
        )
        .unwrap();
    }
    let q = "SELECT (SUM(DISTINCT ?o) AS ?sum) WHERE { <urn:g> <urn:o> ?o }";

    // Measure the fresh build's peak. The remaining pool capacity covers that
    // peak and the tiny retained result, but cannot also cover the old operators.
    let peak = Arc::new(AtomicU64::new(0));
    let used = Arc::new(AtomicU64::new(0));
    let (peak_grow, used_grow, used_drop) = (peak.clone(), used.clone(), used.clone());
    let parent = sparkles_budget::MemoryDomain::unpooled().parent(
        move |bytes| {
            let total = used_grow.fetch_add(bytes, Ordering::Relaxed) + bytes;
            peak_grow.fetch_max(total, Ordering::Relaxed);
            Ok(())
        },
        move |bytes| {
            used_drop.fetch_sub(bytes, Ordering::Relaxed);
        },
    );
    let query = sparkles_core::sparql::parse_query(q, None, &[]).unwrap();
    let mut probe = Circuit::new(compile(&query, None).unwrap(), None);
    probe.set_pool(None, Some(parent));
    probe.build(s.snapshot(), &Control::none()).unwrap();
    assert!(probe.root.bytes() > sparkles_budget::LIVE_SLACK);
    drop(probe);
    assert_eq!(used.load(Ordering::Relaxed), 0);
    let tight_cap = peak.load(Ordering::Relaxed) + (128 << 10);

    // 1. A catalog switch publishes the replacement but keeps its retired lease
    // while a competing round tries to start rebuilding it.
    {
        let pool = QueryPool::new(64 << 20);
        let rt = Runtime::open_with_pool(
            None,
            s.dataset_id(),
            RuntimeOptions::default(),
            Some(pool.clone()),
        );
        let host = Arc::new(ModeHost {
            errors: Mutex::new(AggregateErrors::Jena),
            inference: Mutex::new(None),
        });
        rt.set_host(host.clone());
        rt.put(&s, "agg", ViewDef::table(q)).unwrap();
        rt.round(&s);
        assert!(pool.granted() > sparkles_budget::LIVE_SLACK);

        let filler = pool
            .work_parent()
            .reserve(pool.capacity() - tight_cap)
            .unwrap();
        *host.errors.lock() = AggregateErrors::Sparkles;
        rt.refresh_mode();
        let (target, lagging) = rt.lagging_cells(&mut rt.reg.lock());
        let mut retirement = DeferredDrops::default();
        assert!(!rt.try_switch_cells(&lagging, &target, &mut retirement));
        assert!(
            !retirement.retired.is_empty(),
            "switch must retain pool credit"
        );
        rt.round(&s);
        assert_eq!(lagging[0].info.lock().status, Status::Building);
        drop(lagging);
        drop(retirement);
        rt.round(&s);

        let info = rt.get(&s, "agg").unwrap();
        assert_eq!(
            info.state,
            ViewState::Current,
            "worker rebuild must not fail over-budget: {info:?}"
        );
        drop(filler);
        rt.close(&s);
        assert_eq!(pool.granted(), 0);
    }

    // 2. A competing live join waits outside the state lock until the catalog's
    // retirement finishes.
    {
        let pool = QueryPool::new(64 << 20);
        let rt = Runtime::open_with_pool(
            None,
            s.dataset_id(),
            RuntimeOptions::default(),
            Some(pool.clone()),
        );
        let host = Arc::new(ModeHost {
            errors: Mutex::new(AggregateErrors::Jena),
            inference: Mutex::new(None),
        });
        rt.set_host(host.clone());
        let live1 = rt.live(&s, q, None, &LiveOptions::default()).unwrap();
        assert!(pool.granted() > sparkles_budget::LIVE_SLACK);

        let filler = pool
            .work_parent()
            .reserve(pool.capacity() - tight_cap)
            .unwrap();
        *host.errors.lock() = AggregateErrors::Sparkles;
        rt.refresh_mode();
        let (target, lagging) = rt.lagging_cells(&mut rt.reg.lock());
        let mut retirement = DeferredDrops::default();
        assert!(!rt.try_switch_cells(&lagging, &target, &mut retirement));
        assert!(
            !retirement.retired.is_empty(),
            "switch must retain pool credit"
        );
        drop(lagging);
        // A synchronous pool wake on this thread cannot wait for its own release.
        let reentrant = rt.live(&s, q, None, &LiveOptions::default());
        assert_eq!(reentrant.err().unwrap().code(), "view-behind");
        let (waiting, reached) = std::sync::mpsc::channel();
        *rt.retirement_wait_hook.lock() = Some(Arc::new(move || waiting.send(()).unwrap()));
        let joined = std::thread::scope(|scope| {
            let joiner = scope.spawn(|| rt.live(&s, q, None, &LiveOptions::default()));
            let waited = reached.recv_timeout(Duration::from_secs(2));
            drop(retirement);
            (waited, joiner.join().unwrap())
        });
        joined.0.expect("live join did not wait for retirement");
        let live2 = joined
            .1
            .expect("live join rebuild must not fail over-budget");
        assert!(matches!(live2.try_next(), Some(LiveEvent::Snapshot { .. })));

        drop(live2);
        drop(live1);
        drop(filler);
        rt.close(&s);
        assert_eq!(pool.granted(), 0);
    }
}

/// `round()` drops its `busy` cell list before `self.gc()` so a circuit that was
/// busy in Pass 1 and detached before GC releases its `QueryPool` credit before
/// checkpointing and round-completion notification (Neon r1 P2).
#[test]
fn round_drops_busy_cells_before_gc_and_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(dir.path(), StoreOptions::default()).unwrap());
    let mut init = String::from("INSERT DATA { <urn:k0> <urn:keep> 1 . ");
    for i in 0..256 {
        init.push_str(&format!("<urn:b:{i}> <urn:busy> \"{}\". ", "x".repeat(64)));
    }
    init.push('}');
    sparkles_core::sparql::update::update(
        &s,
        &init,
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();

    let pool = QueryPool::new(16 << 20);
    let rt = Runtime::open_with_pool(
        Some(dir.path().to_path_buf()),
        s.dataset_id(),
        RuntimeOptions {
            checkpoint_seconds: 0,
            ..RuntimeOptions::default()
        },
        Some(pool.clone()),
    );
    rt.set_host(Arc::new(OpenHost));
    rt.put(
        &s,
        "keeper",
        ViewDef::table("SELECT ?s WHERE { ?s <urn:keep> ?o }"),
    )
    .unwrap();
    rt.round(&s);
    let keeper_only_granted = pool.granted();

    let live_busy = rt
        .live(
            &s,
            "SELECT ?s ?o WHERE { ?s <urn:busy> ?o }",
            None,
            &LiveOptions::default(),
        )
        .unwrap();
    let busy_cell = {
        let reg = rt.reg.lock();
        let keeper_key = reg
            .views
            .get("keeper")
            .and_then(|e| e.cell.as_ref())
            .map(|k| k.key);
        reg.cells
            .values()
            .find(|c| Some(c.key) != keeper_key)
            .cloned()
            .unwrap()
    };
    let weak_busy = Arc::downgrade(&busy_cell);
    assert!(pool.granted() > keeper_only_granted);

    // Advance keeper so checkpoint runs on the next round, and inspect `weak_busy`
    // and `pool.granted()` from inside `view-checkpoint-written` (after `self.gc()`
    // and before `round()` returns or notifies `epoch`).
    sparkles_core::sparql::update::update(
        &s,
        "INSERT DATA { <urn:k1> <urn:keep> 2 }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let observed = Arc::new(Mutex::new(None));
    let observed_cb = observed.clone();
    let weak_cb = weak_busy.clone();
    let pool_cb = pool.clone();
    s.set_failpoint(
        "view-checkpoint-written",
        Some(Arc::new(move |_| {
            *observed_cb.lock() = Some((weak_cb.strong_count(), pool_cb.granted()));
        })),
    );

    let (released, release) = std::sync::mpsc::channel();
    let release = Mutex::new(release);
    *rt.busy_locked_hook.lock() = Some(Arc::new(move || {
        release.lock().recv_timeout(Duration::from_secs(5)).unwrap();
    }));
    let busy_guard = busy_cell.state.lock();
    let waits_before = rt.busy_waits.load(Ordering::Acquire);
    let round_rt = rt.clone();
    let round_store = s.clone();
    let handle = std::thread::spawn(move || round_rt.round(&round_store));

    // Wait until Pass 1 pushed `busy_cell` into `busy` and Pass 2 started waiting.
    let deadline = Instant::now() + Duration::from_secs(5);
    while rt.busy_waits.load(Ordering::Acquire) == waits_before {
        assert!(Instant::now() < deadline, "round did not enter Pass 2");
        std::thread::yield_now();
    }

    // Detach `busy_cell` before releasing its state lock so `gc()` collects it.
    drop(live_busy);
    drop(busy_guard);
    drop(busy_cell);
    released.send(()).unwrap();
    handle.join().unwrap();
    s.set_failpoint("view-checkpoint-written", None);

    let (strong_at_checkpoint, granted_at_checkpoint) =
        observed.lock().expect("checkpoint failpoint did not fire");
    assert_eq!(
        strong_at_checkpoint, 0,
        "busy Arc<Cell> must be dropped before gc() and checkpoint()"
    );
    assert!(
        granted_at_checkpoint <= keeper_only_granted + (64 << 10),
        "dead busy cell credit must be released before checkpoint(): got {granted_at_checkpoint}, baseline {keeper_only_granted}"
    );

    rt.close(&s);
    assert_eq!(pool.granted(), 0);
}

/// A reader paused between releasing the registry and locking `cell.state` must not
/// accept an old-generation version published after a newer mode was recorded, even
/// under `allow_stale: true` (Sol r1 P2 #1).
#[test]
fn reader_rejects_old_generation_published_after_mode_change() {
    use sparkles_core::sparql::AggregateErrors;

    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    sparkles_core::sparql::update::update(
        &s,
        "INSERT DATA { <urn:a> <urn:g> \"x\" ; <urn:v> 1 . <urn:b> <urn:g> \"x\" }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(ModeHost {
        errors: Mutex::new(AggregateErrors::Jena),
        inference: Mutex::new(None),
    });
    rt.set_host(host.clone());
    rt.put(
        &s,
        "agg",
        ViewDef::table("SELECT (MIN(?v) AS ?m) WHERE { ?s <urn:g> ?g OPTIONAL { ?s <urn:v> ?v } }"),
    )
    .unwrap();
    rt.round(&s);
    let snap_n = s.snapshot();

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let armed = Arc::new(AtomicBool::new(true));
    let release_rx = Mutex::new(release_rx);
    *rt.before_read_state_hook.lock() = Some(Arc::new(move || {
        if armed.swap(false, Ordering::AcqRel) {
            entered_tx.send(()).unwrap();
            let _ = release_rx.lock().recv_timeout(Duration::from_secs(10));
        }
    }));

    let cancelled = Arc::new(AtomicBool::new(false));
    let after_incomplete = cancelled.clone();
    *rt.observer_wait_hook.lock() = Some(Arc::new(move |_| {
        after_incomplete.store(true, Ordering::Release);
    }));
    let reader_rt = rt.clone();
    let reader_snap = snap_n.clone();
    let reader = std::thread::spawn(move || {
        reader_rt.read_with_check(
            &ViewRead {
                name: "agg",
                at: reader_snap.commit,
                snap: Some(&reader_snap),
                allow_stale: true,
                caller: None,
                deadline: Some(Instant::now() + Duration::from_secs(5)),
                aggregate_errors: None,
                memory_parent: None,
                memory_pool: None,
                max_memory_bytes: None,
            },
            &|| {
                if cancelled.load(Ordering::Acquire) {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            },
        )
    });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader did not hit before_read_state_hook");

    // Record generation B via a live join on a different query, then land commit N+1
    // and advance `agg` under generation A (simulating a stale round snapshot).
    *host.errors.lock() = AggregateErrors::Sparkles;
    let _other = rt
        .live(
            &s,
            "SELECT ?s WHERE { ?s <urn:other> ?o }",
            None,
            &LiveOptions::default(),
        )
        .unwrap();
    assert_eq!(rt.mode_gen.load(Ordering::Acquire), 1);

    sparkles_core::sparql::update::update(
        &s,
        "INSERT DATA { <urn:c> <urn:g> \"x\" ; <urn:v> 0 }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let agg_cell = rt
        .reg
        .lock()
        .views
        .get("agg")
        .unwrap()
        .cell
        .clone()
        .unwrap();
    {
        let mut st = agg_cell.state.lock();
        assert_eq!(st.mode_gen, 0);
        let mut deltas = FxHashMap::default();
        let mut deferred = DeferredDrops::default();
        assert!(rt.advance(&s, &agg_cell, &mut st, &mut deltas, &mut deferred));
        assert_eq!(st.circuit.applied, snap_n.commit + 1);
        drop(st);
        drop(deferred);
    }

    // Release the paused reader: it must reject generation A at commit N+1 rather
    // than returning old-mode rows published after B was recorded.
    release_tx.send(()).unwrap();
    let res = reader.join().unwrap();
    *rt.before_read_state_hook.lock() = None;
    *rt.observer_wait_hook.lock() = None;
    assert!(
        matches!(res, Err(Error::Cancelled)),
        "reader accepted stale generation A after B was recorded: {:?}",
        res.map(|r| (r.commit, r.rows))
    );

    // Once a round runs under B, the reader gets the Sparkles result cleanly.
    rt.round(&s);
    let snap_after = s.snapshot();
    assert_eq!(
        read_cells(&rt, &snap_after, "agg"),
        vec!["\"0\"^^<http://www.w3.org/2001/XMLSchema#integer>".to_string()]
    );
}

/// An older host paused while sampling must never supersede a replacement host
/// installed via `set_host` (Sol r1 P2 #3).
#[test]
fn older_host_cannot_supersede_replacement_host_mode() {
    use sparkles_core::sparql::AggregateErrors;

    struct PausingHost {
        errors: AggregateErrors,
        entered: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        armed: AtomicBool,
    }
    impl Host for PausingHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            Err(Error::NotFound("none".into()))
        }
        fn inference(&self) -> Option<Inference> {
            if self.armed.swap(false, Ordering::AcqRel) {
                self.entered.send(()).unwrap();
                let _ = self.release.lock().recv_timeout(Duration::from_secs(10));
            }
            None
        }
        fn aggregate_errors(&self) -> AggregateErrors {
            self.errors
        }
    }

    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let h1 = Arc::new(PausingHost {
        errors: AggregateErrors::Jena,
        entered: entered_tx,
        release: Mutex::new(release_rx),
        armed: AtomicBool::new(false),
    });
    rt.set_host(h1.clone());
    rt.put(
        &s,
        "agg",
        ViewDef::table("SELECT (MIN(?v) AS ?m) WHERE { ?s <urn:v> ?v }"),
    )
    .unwrap();
    rt.round(&s);

    // Arm H1 so `get` pauses while sampling H1, then install H2 (`Sparkles`).
    h1.armed.store(true, Ordering::Release);
    let rt_bg = rt.clone();
    let s_bg = s.clone();
    let t1 = std::thread::spawn(move || rt_bg.get(&s_bg, "agg").unwrap());
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("get did not enter H1::inference");

    let h2 = Arc::new(ModeHost {
        errors: Mutex::new(AggregateErrors::Sparkles),
        inference: Mutex::new(None),
    });
    rt.set_host(h2);
    release_tx.send(()).unwrap();
    let info = t1.join().unwrap();
    assert_eq!(info.state, ViewState::Building);
    assert_eq!(rt.reg.lock().aggregate_errors, AggregateErrors::Sparkles);

    // Calling `get` again sees Sparkles and never reverts to Jena.
    rt.round(&s);
    assert_eq!(rt.reg.lock().aggregate_errors, AggregateErrors::Sparkles);
    assert_eq!(rt.get(&s, "agg").unwrap().state, ViewState::Current);
}

#[test]
fn a_new_host_revision_publishes_after_a_concurrent_older_revision() {
    use sparkles_core::sparql::AggregateErrors;
    use std::sync::mpsc::channel;

    let store = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(ModeHost {
        errors: Mutex::new(AggregateErrors::Jena),
        inference: Mutex::new(None),
    });
    rt.set_host(host.clone());

    let (before_host, paused) = channel();
    let (resume, resumed) = channel();
    let resumed = Mutex::new(resumed);
    let once = AtomicBool::new(true);
    *rt.before_mode_host_hook.lock() = Some(Arc::new(move || {
        if once.swap(false, Ordering::AcqRel) {
            before_host.send(()).unwrap();
            resumed.lock().recv_timeout(Duration::from_secs(5)).unwrap();
        }
    }));

    std::thread::scope(|scope| {
        let refresh = scope.spawn(|| rt.refresh_mode());
        paused.recv_timeout(Duration::from_secs(5)).unwrap();
        rt.refresh_mode();
        assert_eq!(rt.reg.lock().host_seq, rt.host_seq());
        *host.errors.lock() = AggregateErrors::Sparkles;
        rt.mode_changed();
        resume.send(()).unwrap();
        refresh.join().unwrap();
    });
    let reg = rt.reg.lock();
    assert_eq!(reg.host_seq, rt.host_seq());
    assert_eq!(reg.aggregate_errors, AggregateErrors::Sparkles);
    assert_eq!(reg.mode_gen, 1);
}

#[test]
fn timed_view_read_expires_while_metadata_is_held() {
    use std::sync::mpsc::channel;

    let store = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(
        None,
        store.dataset_id(),
        RuntimeOptions {
            view_wait: Duration::from_secs(5),
            ..RuntimeOptions::default()
        },
    );
    rt.set_host(Arc::new(OpenHost));
    rt.put(
        &store,
        "v",
        ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }"),
    )
    .unwrap();
    rt.round(&store);
    let cell = rt.reg.lock().view("v").unwrap().cell.clone().unwrap();

    let (probed, after_probe) = channel();
    let (resume, resumed) = channel();
    let resumed = Mutex::new(resumed);
    *rt.before_read_state_hook.lock() = Some(Arc::new(move || {
        probed.send(()).unwrap();
        resumed.lock().recv_timeout(Duration::from_secs(5)).unwrap();
    }));
    let (waiting, waited) = channel();
    *rt.observer_wait_hook.lock() = Some(Arc::new(move |_| {
        waiting.send(()).unwrap();
    }));
    let (done, completed) = channel();
    std::thread::scope(|scope| {
        let read = scope.spawn(|| {
            let snap = store.snapshot();
            done.send(
                rt.read(&ViewRead {
                    name: "v",
                    at: snap.commit,
                    snap: Some(&snap),
                    caller: None,
                    allow_stale: true,
                    deadline: Some(Instant::now() + Duration::from_secs(1)),
                    aggregate_errors: None,
                    memory_parent: None,
                    memory_pool: None,
                    max_memory_bytes: None,
                })
                .map(|_| ()),
            )
            .unwrap();
        });
        after_probe.recv_timeout(Duration::from_secs(5)).unwrap();
        let metadata = cell.info.lock();
        resume.send(()).unwrap();
        let observed = waited.recv_timeout(Duration::from_secs(2));
        let result = completed.recv_timeout(Duration::from_secs(2));
        drop(metadata);
        read.join().unwrap();
        observed.expect("the read did not reach a bounded wait with metadata held");
        assert!(matches!(result, Ok(Err(Error::Timeout))), "{result:?}");
    });
}

#[test]
fn timed_view_observers_do_not_sample_a_paused_host() {
    struct PausedHost {
        entered: std::sync::mpsc::Sender<()>,
        release: Arc<(Mutex<bool>, Condvar)>,
    }
    impl Host for PausedHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            unreachable!()
        }
        fn inference(&self) -> Option<Inference> {
            let (ready, cv) = &*self.release;
            let mut ready = ready.lock();
            let _ = self.entered.send(());
            while !*ready {
                cv.wait(&mut ready);
            }
            None
        }
        fn aggregate_errors(&self) -> sparkles_core::sparql::AggregateErrors {
            self.inference();
            sparkles_core::sparql::AggregateErrors::default()
        }
    }

    let store = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    rt.put(&store, "v", ViewDef::table("SELECT ?s WHERE { ?s ?p ?o }"))
        .unwrap();
    rt.round(&store);

    let (entered, sampling) = std::sync::mpsc::channel();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    rt.set_host(Arc::new(PausedHost {
        entered,
        release: release.clone(),
    }));
    std::thread::scope(|scope| {
        let round = scope.spawn(|| rt.round(&store));
        sampling.recv_timeout(Duration::from_secs(5)).unwrap();
        let (done, completed) = std::sync::mpsc::channel();
        let rt = &rt;
        let store = &store;
        let observers = scope.spawn(move || {
            let snap = store.snapshot();
            let read = |name| {
                rt.read(&ViewRead {
                    name,
                    at: snap.commit,
                    snap: Some(&snap),
                    allow_stale: true,
                    caller: None,
                    deadline: Some(Instant::now() + Duration::from_millis(30)),
                    aggregate_errors: None,
                    memory_parent: None,
                    memory_pool: None,
                    max_memory_bytes: None,
                })
            };
            done.send((
                rt.view_reading("v", None),
                read("missing").err().unwrap(),
                read("v").err(),
                rt.wait_built("v", Duration::from_millis(30)),
            ))
            .unwrap();
        });
        let result = completed.recv_timeout(Duration::from_secs(2));
        *release.0.lock() = true;
        release.1.notify_all();
        observers.join().unwrap();
        round.join().unwrap();
        let (warning, missing, read, waited) =
            result.expect("timed observer waited for a host callback");
        assert!(warning.is_none());
        assert_eq!(missing.code(), "view-not-found");
        assert!(matches!(read, Some(Error::Timeout)));
        let info = waited.unwrap();
        assert_eq!(info.state, ViewState::Building);
        assert_eq!(info.commit, None);
    });
}

#[test]
fn wait_built_returns_a_single_snapshot() {
    let store = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    let query = "SELECT ?s WHERE { ?s <urn:p> ?o }";
    rt.put(&store, "v", ViewDef::table(query)).unwrap();
    let cell = rt.reg.lock().view("v").unwrap().cell.clone().unwrap();

    // Pause after the waiter has rendered Building, then finish a worker build
    // under the state lock while the registry is still held by the waiter.
    let (observed, at_observation) = std::sync::mpsc::channel();
    let (finish, finished) = std::sync::mpsc::channel();
    let finished = Mutex::new(Some(finished));
    *rt.wait_info_hook.lock() = Some(Arc::new(move || {
        if let Some(finished) = finished.lock().take() {
            observed.send(()).unwrap();
            finished.recv_timeout(Duration::from_secs(5)).unwrap();
        }
    }));
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| rt.wait_built("v", Duration::from_secs(2)).unwrap());
        at_observation.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut deferred = DeferredDrops::default();
        rt.build(&store, &cell, &mut cell.state.lock(), &mut deferred);
        finish.send(()).unwrap();
        let info = waiter.join().unwrap();
        assert_eq!(info.state, ViewState::Current);
        assert_eq!(info.commit, Some(store.snapshot().commit));
        assert_eq!(info.rows, 1);
    });
}

#[test]
fn ready_pass_publishes_commit_and_rows_atomically() {
    let store = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    let query = "SELECT ?s WHERE { ?s <urn:p> ?o }";
    rt.put(&store, "v", ViewDef::table(query)).unwrap();
    let cell = rt.reg.lock().view("v").unwrap().cell.clone().unwrap();

    // For both builders, metadata remains Building until the pass is published.
    for live in [false, true] {
        rt.rebuild("v").unwrap();
        let before = cell.info.lock().passes;
        let (publishing, at_publish) = std::sync::mpsc::channel();
        let (publish, published) = std::sync::mpsc::channel();
        let published = Mutex::new(published);
        *rt.note_pass_hook.lock() = Some(Arc::new(move || {
            publishing.send(()).unwrap();
            published
                .lock()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        }));
        std::thread::scope(|scope| {
            let builder = scope.spawn(|| {
                if live {
                    rt.live(&store, query, None, &LiveOptions::default())
                        .unwrap();
                } else {
                    rt.round(&store);
                }
            });
            at_publish.recv_timeout(Duration::from_secs(2)).unwrap();
            let during = rt.wait_built("v", Duration::ZERO).unwrap();
            publish.send(()).unwrap();
            builder.join().unwrap();
            assert_eq!(during.state, ViewState::Building);
            assert_eq!(during.commit, None);
            let after = rt.wait_built("v", Duration::ZERO).unwrap();
            assert_eq!(after.state, ViewState::Current);
            assert_eq!(after.commit, Some(store.snapshot().commit));
            assert_eq!(after.rows, 1);
            assert_eq!(after.passes, before + 1);
        });
    }
}

/// A runtime with view `v` under the Sparkles reading of aggregate errors, which a
/// read under the Jena reading evaluates as an eager fallback rebuild.
fn eager_fallback_fixture() -> (Store, Arc<Runtime>) {
    use sparkles_core::sparql::AggregateErrors;

    let store = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(ModeHost {
        errors: Mutex::new(AggregateErrors::Sparkles),
        inference: Mutex::new(None),
    }));
    rt.put(
        &store,
        "v",
        ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }"),
    )
    .unwrap();
    rt.round(&store);
    (store, rt)
}

#[test]
fn eager_view_fallback_observes_cancellation_during_evaluation() {
    use crate::runtime::FallbackEvent;
    use sparkles_core::sparql::AggregateErrors;
    use std::{cell::Cell, rc::Rc};

    let (store, rt) = eager_fallback_fixture();
    let cancelled = Arc::new(AtomicBool::new(false));
    let evaluating = Arc::new(AtomicBool::new(false));
    let staged = Arc::new(AtomicU64::new(0));
    let triggered = Arc::new(AtomicU64::new(0));
    let parent = {
        let (flag, evaluating, staged, triggered) = (
            cancelled.clone(),
            evaluating.clone(),
            staged.clone(),
            triggered.clone(),
        );
        sparkles_budget::MemoryDomain::unpooled().parent(
            move |_| {
                // Staging reservations succeed without cancelling. The first
                // reservation after evaluation starts sets the flag.
                if evaluating.load(Ordering::Acquire) {
                    triggered.fetch_add(1, Ordering::Relaxed);
                    flag.store(true, Ordering::Release);
                } else {
                    staged.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            },
            |_| {},
        )
    };
    let built = Rc::new(Cell::new(false));
    let _hook = {
        let (flag, evaluating, built) = (cancelled.clone(), evaluating.clone(), built.clone());
        crate::runtime::set_fallback_hook(move |event| match event {
            FallbackEvent::Evaluating(_) => {
                assert!(
                    !flag.load(Ordering::Acquire),
                    "staging must not cancel the fallback"
                );
                evaluating.store(true, Ordering::Release);
            }
            FallbackEvent::Built => built.set(true),
            FallbackEvent::Decoded(_) => {}
        })
    };
    let snap = store.snapshot();
    let r = ViewRead {
        name: "v",
        at: snap.commit,
        snap: Some(&snap),
        allow_stale: true,
        caller: None,
        deadline: Some(Instant::now() + Duration::from_secs(5)),
        aggregate_errors: Some(AggregateErrors::Jena),
        memory_parent: Some(&|| Ok(parent.clone())),
        memory_pool: None,
        max_memory_bytes: None,
    };
    let result = rt.read_controlled(&r, &|| Ok(()), &|| {
        sparkles_core::task::Cancellation::from_flags([cancelled.clone()])
    });
    assert!(
        staged.load(Ordering::Relaxed) > 0,
        "the rebuild's staging did not reach the parent before evaluation"
    );
    assert!(
        evaluating.load(Ordering::Acquire),
        "the fallback did not start evaluating"
    );
    assert!(
        triggered.load(Ordering::Relaxed) > 0,
        "no parent reservation ran during evaluation"
    );
    assert!(
        !built.get(),
        "the evaluation pass returned without observing cancellation"
    );
    assert!(matches!(result, Err(Error::Cancelled)));
}

#[test]
fn eager_view_fallback_frees_rows_before_credit_on_late_cancellation() {
    use crate::runtime::FallbackEvent;
    use crate::test_alloc::FreeWatch;
    use sparkles_core::sparql::AggregateErrors;
    use std::rc::Rc;

    let (store, rt) = eager_fallback_fixture();
    let cancelled = Arc::new(AtomicBool::new(false));
    let live_releases = Arc::new(AtomicU64::new(0));
    let freed_releases = Arc::new(AtomicU64::new(0));
    let foreign = Arc::new(AtomicBool::new(false));
    let test_thread = std::thread::current().id();
    let parent = {
        let (live, freed, foreign) = (
            live_releases.clone(),
            freed_releases.clone(),
            foreign.clone(),
        );
        sparkles_budget::MemoryDomain::unpooled().parent(
            |_| Ok(()),
            move |bytes| {
                if bytes == 0 {
                    return;
                }
                if std::thread::current().id() != test_thread {
                    foreign.store(true, Ordering::Relaxed);
                } else if FreeWatch::live() {
                    live.fetch_add(1, Ordering::Relaxed);
                } else if FreeWatch::freed() {
                    freed.fetch_add(1, Ordering::Relaxed);
                }
            },
        )
    };
    let watch = Rc::new(FreeWatch::new());
    let decoded = Rc::new(std::cell::Cell::new(0usize));
    let _hook = {
        let (flag, watch, decoded) = (cancelled.clone(), watch.clone(), decoded.clone());
        crate::runtime::set_fallback_hook(move |event| {
            if let FallbackEvent::Decoded(rows) = event {
                // Watch the decoded rows' buffer and cancel before the final check.
                decoded.set(rows.len());
                watch.arm(rows.as_ptr().cast());
                flag.store(true, Ordering::Release);
            }
        })
    };
    let snap = store.snapshot();
    let result = rt.read_controlled(
        &ViewRead {
            name: "v",
            at: snap.commit,
            snap: Some(&snap),
            allow_stale: true,
            caller: None,
            deadline: Some(Instant::now() + Duration::from_secs(5)),
            aggregate_errors: Some(AggregateErrors::Jena),
            memory_parent: Some(&|| Ok(parent.clone())),
            memory_pool: None,
            max_memory_bytes: None,
        },
        &|| Ok(()),
        &|| sparkles_core::task::Cancellation::from_flags([cancelled.clone()]),
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(decoded.get(), 1, "the fallback did not decode its row");
    assert!(FreeWatch::freed(), "the decoded rows were not freed");
    assert!(
        !foreign.load(Ordering::Relaxed),
        "parent credit returned on another thread"
    );
    assert_eq!(
        live_releases.load(Ordering::Relaxed),
        0,
        "parent credit returned while the decoded rows were still allocated"
    );
    assert!(
        freed_releases.load(Ordering::Relaxed) > 0,
        "no parent credit returned after the decoded rows were freed"
    );
}

#[test]
fn eager_view_fallback_stops_installing_rows_after_cancellation() {
    use sparkles_core::sparql::AggregateErrors;

    let store = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    let values = (0..300)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    rt.put(
        &store,
        "v",
        ViewDef::table(format!("SELECT * WHERE {{ VALUES ?n {{ {values} }} }}")),
    )
    .unwrap();
    rt.round(&store);

    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let installed = Arc::new(AtomicU64::new(0));
    let admitted = installed.clone();
    let row_bytes = crate::zset::row_bytes(1);
    // Inline integer VALUES needs no budget reservation before result installation
    // beyond the read's exact admission of the fallback's staging, which follows the
    // refusal of its rounded chunk. Refuse rounded credit so each installed row
    // reaches the parent separately.
    let staged = AtomicBool::new(false);
    let parent = sparkles_budget::MemoryDomain::unpooled().parent(
        move |bytes| {
            if bytes > row_bytes {
                if !bytes.is_multiple_of(sparkles_budget::LIVE_STEP)
                    && admitted.load(Ordering::Relaxed) == 0
                    && !staged.swap(true, Ordering::Relaxed)
                {
                    return Ok(());
                }
                return Err(sparkles_budget::ParentRefused::Overflow);
            }
            assert_eq!(bytes, row_bytes);
            admitted.fetch_add(1, Ordering::Relaxed);
            flag.store(true, Ordering::Release);
            Ok(())
        },
        |_| {},
    );
    let snap = store.snapshot();
    let result = rt.read_controlled(
        &ViewRead {
            name: "v",
            at: snap.commit,
            snap: Some(&snap),
            allow_stale: true,
            caller: None,
            deadline: None,
            aggregate_errors: Some(AggregateErrors::Sparkles),
            memory_parent: Some(&|| Ok(parent.clone())),
            memory_pool: None,
            max_memory_bytes: None,
        },
        &|| Ok(()),
        &|| sparkles_core::task::Cancellation::from_flags([cancelled.clone()]),
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(installed.load(Ordering::Relaxed), 256);
}

fn assert_ordered_eager_fallback_stops_window_scan(
    hook: &'static std::thread::LocalKey<crate::ops::window::ScanHook>,
    cancel_at: usize,
) {
    use sparkles_core::sparql::AggregateErrors;
    use std::{cell::Cell, rc::Rc};

    let store = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(None, store.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    let values = (0..600)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    rt.put(
        &store,
        "v",
        ViewDef::table(format!(
            "SELECT * WHERE {{ VALUES ?n {{ {values} }} }} ORDER BY ?n LIMIT 1 OFFSET 550"
        )),
    )
    .unwrap();
    rt.round(&store);

    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let steps = Rc::new(Cell::new(0));
    let visits = steps.clone();
    hook.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            let step = visits.get() + 1;
            visits.set(step);
            if step == cancel_at {
                flag.store(true, Ordering::Release);
            }
        }));
    });
    let snap = store.snapshot();
    let result = rt.read_controlled(
        &ViewRead {
            name: "v",
            at: snap.commit,
            snap: Some(&snap),
            allow_stale: true,
            caller: None,
            deadline: None,
            aggregate_errors: Some(AggregateErrors::Sparkles),
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        },
        &|| Ok(()),
        &|| sparkles_core::task::Cancellation::from_flags([cancelled.clone()]),
    );
    hook.with(|slot| *slot.borrow_mut() = None);
    assert!(matches!(result, Err(Error::Cancelled)));
    let visited = steps.get();
    assert!(
        (cancel_at..=cancel_at + 256).contains(&visited),
        "visited {visited} entries with cancellation triggered at {cancel_at}"
    );
}

#[test]
fn ordered_eager_fallback_stops_window_output_scan_after_cancellation() {
    use crate::ops::window::OUTPUT_SCAN_STEP;

    assert_ordered_eager_fallback_stops_window_scan(&OUTPUT_SCAN_STEP, 1);
}

#[test]
fn ordered_eager_fallback_stops_window_fill_accounting_after_cancellation() {
    use crate::ops::window::BYTE_SCAN_STEP;

    assert_ordered_eager_fallback_stops_window_scan(&BYTE_SCAN_STEP, 1);
}

#[test]
fn ordered_eager_fallback_stops_window_final_accounting_after_cancellation() {
    use crate::ops::window::BYTE_SCAN_STEP;

    // The fill accounts for all 600 distinct retained entries before finalization.
    assert_ordered_eager_fallback_stops_window_scan(&BYTE_SCAN_STEP, 601);
}

/// `wait_built` enforces its timeout while the registry is held, and both `open_view`
/// and `wait_built` terminate when a round advances the epoch after observation
/// and before the timed wait begins.
#[test]
fn timed_observers_honor_bounds_when_the_epoch_advances_at_expiry() {
    let s = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(
        None,
        s.dataset_id(),
        RuntimeOptions {
            view_wait: Duration::from_millis(40),
            ..RuntimeOptions::default()
        },
    );
    rt.set_host(Arc::new(OpenHost));
    rt.put(&s, "v", ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }"))
        .unwrap();

    // 1. Registry held past timeout: `wait_built` returns `Timeout` promptly.
    {
        let _reg = rt.reg.lock();
        let t0 = Instant::now();
        let res = rt.wait_built("v", Duration::from_millis(30));
        assert!(
            matches!(res, Err(Error::Timeout)),
            "expected Timeout while registry held, got {res:?}"
        );
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    let waits = Arc::new(AtomicUsize::new(0));
    let waits_in_hook = waits.clone();
    let runtime = Arc::downgrade(&rt);
    *rt.observer_wait_hook.lock() = Some(Arc::new(move |until| {
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
        let rt = runtime.upgrade().unwrap();
        *rt.epoch.lock() += 1;
        waits_in_hook.fetch_add(1, Ordering::Release);
    }));

    let snap = s.snapshot();
    let t0 = Instant::now();
    let open_res = rt.open_view(
        &ViewOpen {
            read: ViewRead {
                name: "v",
                at: snap.commit,
                snap: Some(&snap),
                allow_stale: false,
                caller: None,
                deadline: None,
                aggregate_errors: None,
                memory_parent: None,
                memory_pool: None,
                max_memory_bytes: None,
            },
        },
        &|| Ok(()),
        &mut |_| Ok(()),
    );
    assert_eq!(open_res.err().unwrap().code(), "view-behind");
    assert!(t0.elapsed() < Duration::from_secs(2));

    let t1 = Instant::now();
    let waited = rt.wait_built("v", Duration::from_millis(40)).unwrap();
    assert_eq!(waited.state, ViewState::Building);
    assert!(t1.elapsed() < Duration::from_secs(2));

    assert_eq!(waits.load(Ordering::Acquire), 2, "one wait per call");
}

/// Budget enforcement walks the catalog once when every view fits, and at most once
/// more to group the names of the cells that have a view to suspend. Aliases of one
/// cell with different budgets are decided one by one, a pool that the views' state
/// passes suspends the cells in the order the round finished them, and a cell's
/// contribution leaves the total only with its last view.
#[test]
fn budgets_group_the_views_of_each_cell() {
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::from("INSERT DATA { ");
    for i in 0..64 {
        data.push_str(&format!(
            "<urn:s{i}> <urn:p> <urn:o{i}> . <urn:s{i}> <urn:q> <urn:o{i}> . <urn:s{i}> <urn:r> <urn:o{i}> . "
        ));
    }
    data.push('}');
    sparkles_core::sparql::update::update(
        &s,
        &data,
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    let big = 1u64 << 40;
    let define = |name: &str, q: &str, budget: u64| {
        let mut def = crate::views::ViewDef::table(q);
        def.memory_bytes = budget;
        rt.put(&s, name, def).unwrap();
    };
    let q1 = "SELECT ?s ?o WHERE { ?s <urn:p> ?o }";
    define("a1", q1, big);
    define("a2", q1, 64);
    define("a3", q1, big);
    define("b", "SELECT ?s ?o WHERE { ?s <urn:q> ?o }", big);
    define("c", "SELECT ?s ?o WHERE { ?s <urn:r> ?o }", big);
    // more cells that fit, so that a scan per cell would show
    for i in 0..16 {
        define(
            &format!("d{i:02}"),
            &format!("SELECT ?s WHERE {{ ?s <urn:p> <urn:o{i}> }}"),
            big,
        );
    }
    let scans = || rt.budget_scans.load(Ordering::Relaxed);
    rt.round(&s);
    let cell = |name: &str| rt.reg.lock().views.get(name).unwrap().cell.clone();
    let suspended = |name: &str| rt.reg.lock().views.get(name).unwrap().suspended.clone();
    let (c1, c2, c3) = (cell("a1").unwrap(), cell("b").unwrap(), cell("c").unwrap());
    assert_eq!(c1.key, cell("a3").unwrap().key, "aliases share a cell");
    // the round's own enforcement suspended a2 alone
    assert!(
        suspended("a2").is_some_and(|w| w.contains("memoryBytes 64")),
        "{:?}",
        suspended("a2")
    );
    for name in ["a1", "a3", "b", "c"] {
        assert!(cell(name).is_some(), "{name} stays attached");
    }

    // every view fits: one walk for 19 cells
    let before = scans();
    let fits: Vec<(Arc<Cell>, u64)> = rt
        .reg
        .lock()
        .cells
        .values()
        .map(|c| (c.clone(), 0))
        .collect();
    assert!(fits.len() >= 19, "{}", fits.len());
    rt.budgets(&fits);
    assert_eq!(scans() - before, 1);
    let before = scans();
    rt.round(&s);
    assert_eq!(scans() - before, 1, "a round whose views fit walks once");

    // aliases with different budgets: only the one its state passes is suspended
    let middle = big / 2;
    define("a4", q1, middle);
    rt.round(&s);
    assert!(cell("a4").is_some());
    let before = scans();
    rt.budgets(&[(c1.clone(), middle + 1), (c1.clone(), middle + 1)]);
    assert_eq!(scans() - before, 2, "one more walk to group the names");
    assert!(suspended("a4").is_some_and(|w| w.contains(&format!("memoryBytes {middle}"))));
    for name in ["a1", "a3"] {
        assert!(cell(name).is_some(), "{name} stays attached");
    }

    // a pool the views' state passes by one byte: the first finished cell goes, its
    // contribution leaves the total, and the cells after it stay
    let contribution = |c: &Cell| {
        let info = c.info.lock();
        info.bytes.saturating_sub(info.published_bytes)
    };
    let others: u64 = rt
        .reg
        .lock()
        .views
        .values()
        .filter_map(|e| e.cell.as_ref())
        .map(|c| (c.key, contribution(c)))
        .collect::<FxHashMap<_, _>>()
        .values()
        .sum();
    assert!(contribution(&c2) > 0 && contribution(&c1) > 0);
    let pool = others + rt.published_views.load(Ordering::Relaxed) - 1;
    rt.opts.write().views_memory = Some(pool);
    rt.budgets(&[(c2.clone(), 0), (c1.clone(), 0), (c3.clone(), 0)]);
    assert!(
        suspended("b").is_some_and(|w| w.contains(&format!("--views-memory {pool}"))),
        "{:?}",
        suspended("b")
    );
    for name in ["a1", "a3", "c"] {
        assert!(cell(name).is_some(), "{name} stays attached");
    }

    // a pool every cell passes: both aliases go together, decided before either is
    // released, and a view detached by a delete is not listed
    rt.delete("d00").unwrap();
    rt.opts.write().views_memory = Some(0);
    rt.budgets(&[(c1.clone(), 0), (c3.clone(), 0)]);
    for name in ["a1", "a3", "c"] {
        assert!(
            suspended(name).is_some_and(|w| w.contains("--views-memory 0")),
            "{name}: {:?}",
            suspended(name)
        );
        assert!(cell(name).is_none(), "{name} is detached");
    }
    assert!(suspended("d01").is_none());
}

#[test]
fn named_view_limit_refuses_the_build_before_publication() {
    let s = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(
        &s,
        "INSERT DATA { <urn:s> <urn:p> <urn:o> }",
        &Default::default(),
    )
    .unwrap();
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    let mut def = crate::views::ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }");
    def.memory_bytes = 1;
    rt.put(&s, "tiny", def).unwrap();
    let cell = rt.reg.lock().views["tiny"].cell.clone().unwrap();
    let attempts = cell.state.lock().circuit.version_publish_attempts;
    rt.round(&s);
    let info = cell.info.lock().clone();
    assert!(
        matches!(&info.status, Status::Failed { code, .. } if code == "over-budget"),
        "{info:?}"
    );
    assert_eq!(info.passes, 0);
    assert_eq!(cell.state.lock().circuit.version_publish_attempts, attempts);
}

#[test]
fn named_view_limit_follows_shared_circuit_consumers_and_rebuilds() {
    let s = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    let query = "SELECT ?s WHERE { ?s <urn:p> ?o }";
    let mut def = crate::views::ViewDef::table(query);
    def.memory_bytes = 1 << 20;
    rt.put(&s, "named", def).unwrap();
    let cell = rt.reg.lock().views["named"].cell.clone().unwrap();
    let check = |limit| {
        let st = cell.state.lock();
        assert_eq!(st.circuit.local_limit(), Some(limit));
        let fresh = st.fresh(None).unwrap();
        assert_eq!(fresh.local_limit(), Some(limit));
        assert_eq!(fresh.max_memory_bytes, Some(limit));
    };
    check(1 << 20);
    let live = rt
        .live(
            &s,
            query,
            None,
            &LiveOptions {
                max_memory_bytes: Some(4 << 20),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(rt.reg.lock().cells.len(), 1);
    check(4 << 20);
    live.close();
    // No maintenance pass has had a chance to prune the departed subscriber.
    // Both the streaming plan and the eager fallback must use the view's limit.
    use sparkles_core::sparql::AggregateErrors;
    let snap = s.snapshot();
    let mut open = ViewOpen {
        read: ViewRead {
            name: "named",
            at: snap.commit,
            snap: Some(&snap),
            allow_stale: false,
            caller: None,
            deadline: None,
            aggregate_errors: Some(AggregateErrors::Sparkles),
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        },
    };
    let OpenedView::Rebuild(rebuild) = rt.open_view(&open, &|| Ok(()), &mut |_| Ok(())).unwrap()
    else {
        panic!("changing aggregate mode must rebuild");
    };
    assert_eq!(rebuild.max_memory_bytes, Some(1 << 20));
    for request in [None, Some(2 << 20), Some(512 << 10)] {
        open.read.max_memory_bytes = request;
        let seen = std::rc::Rc::new(std::cell::Cell::new(None));
        let observed = seen.clone();
        let _hook = crate::runtime::set_fallback_hook(move |event| {
            if let crate::runtime::FallbackEvent::Evaluating(limit) = event {
                observed.set(limit);
            }
        });
        let rows = rt.read(&open.read).unwrap();
        assert_eq!(rows.evaluated_under, Some(AggregateErrors::Sparkles));
        assert_eq!(seen.get(), Some(request.unwrap_or(u64::MAX).min(1 << 20)));
    }
    rt.round(&s);
    check(1 << 20);
}
