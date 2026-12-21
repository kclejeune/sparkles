use super::*;
use parking_lot::Mutex;
use sparkles_core::Error;
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::StoreOptions;
use std::sync::atomic::Ordering;
use std::time::Duration;

fn configured(grouped: bool) -> (tempfile::TempDir, Store, Arc<ShaclGuard>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        StoreOptions {
            group_commit: grouped,
            ..Default::default()
        },
    )
    .unwrap();
    let cfg = ValidationConfig {
        format: CONFIG_FORMAT,
        language: Some(GuardLanguage::Shacl),
        mode: GuardMode::Reject,
        shapes: ShapesSource {
            inline: Some(
                "@prefix sh: <http://www.w3.org/ns/shacl#> . \
                     <urn:Shape> a sh:NodeShape ; sh:targetNode <urn:hub> ; \
                     sh:property [ sh:path <urn:link> ; sh:maxCount 1 ] ."
                    .into(),
            ),
            ..Default::default()
        },
        data_graph: DataGraphSel::Named("default".into()),
        include_inferences: false,
        threshold: Severity::Violation,
        baseline: Default::default(),
        timeout_seconds: 60.0,
        report_limit: 100,
        updated: None,
    };
    let SetOutcome::Installed(guard, _) = set_config(&store, Some(cfg)).unwrap() else {
        panic!("the empty dataset conforms");
    };
    (dir, store, guard)
}

fn graph_configured(
    grouped: bool,
    mode: GuardMode,
    policy: BaselinePolicy,
) -> (tempfile::TempDir, Store, Arc<ShaclGuard>) {
    let (dir, store, previous) = configured(grouped);
    update(
        &store,
        "INSERT DATA { GRAPH <urn:shapes> { \
             <urn:Shape> a <http://www.w3.org/ns/shacl#NodeShape> ; \
             <http://www.w3.org/ns/shacl#targetNode> <urn:hub> ; \
             <http://www.w3.org/ns/shacl#property> <urn:P> . \
             <urn:P> <http://www.w3.org/ns/shacl#path> <urn:link> ; \
             <http://www.w3.org/ns/shacl#maxCount> 2 } }",
        &QueryOptions::default(),
    )
    .unwrap();
    let mut cfg = previous.config().clone();
    cfg.mode = mode;
    cfg.baseline = policy;
    cfg.shapes = ShapesSource {
        graphs: Some(vec!["urn:shapes".into()]),
        ..Default::default()
    };
    let SetOutcome::Installed(guard, _) = set_config(&store, Some(cfg)).unwrap() else {
        panic!("the empty data graph conforms to maxCount 2");
    };
    (dir, store, guard)
}

fn change_count(
    store: &Store,
    value: &str,
    opts: &QueryOptions,
) -> sparkles_core::Result<sparkles_core::sparql::update::UpdateStats> {
    update(
        store,
        &format!(
            "DELETE WHERE {{ GRAPH <urn:shapes> {{ <urn:P> \
            <http://www.w3.org/ns/shacl#maxCount> ?n }} }}; \
            INSERT DATA {{ GRAPH <urn:shapes> {{ <urn:P> \
            <http://www.w3.org/ns/shacl#maxCount> {value} }} }}"
        ),
        opts,
    )
}

fn bypass() -> QueryOptions {
    QueryOptions {
        write: WriteOptions {
            bypass_validation: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn grandfather_repair_does_not_introduce_nonblocking_warnings() {
    for mode in [GuardMode::Reject, GuardMode::Warn] {
        let (_dir, store, guard) = graph_configured(false, mode, BaselinePolicy::Grandfather);
        update(
            &store,
            "INSERT DATA { <urn:hub> <urn:link> <urn:one>, <urn:two> }",
            &bypass(),
        )
        .unwrap();
        change_count(&store, "\"bad\"", &bypass()).unwrap();
        let result = update(
            &store,
            "DELETE WHERE { GRAPH <urn:shapes> { <urn:P> <http://www.w3.org/ns/shacl#maxCount> ?n } }; \
             INSERT DATA { GRAPH <urn:shapes> { <urn:P> <http://www.w3.org/ns/shacl#maxCount> 1 ; \
             <http://www.w3.org/ns/shacl#severity> <http://www.w3.org/ns/shacl#Warning> } }",
            &QueryOptions::default(),
        );
        let summary = result
            .expect("a warning is below the Violation threshold")
            .commit
            .unwrap()
            .validation
            .unwrap();
        assert_eq!(
            (summary.status, summary.blocking, summary.introduced),
            (GuardStatus::Passed, 0, Some(0))
        );
        assert_eq!(summary.by_severity.warning, 1);
        assert_eq!(
            guard.inner.baseline().as_ref().unwrap().conforms,
            Some(true)
        );
    }
}

fn bypassed_shapes_change(grouped: bool) {
    let (_dir, store, guard) = graph_configured(grouped, GuardMode::Reject, BaselinePolicy::Strict);
    update(
        &store,
        "DELETE DATA { GRAPH <urn:shapes> { <urn:P> \
             <http://www.w3.org/ns/shacl#maxCount> 2 } }; \
             INSERT DATA { GRAPH <urn:shapes> { <urn:P> \
             <http://www.w3.org/ns/shacl#maxCount> 1 } }",
        &QueryOptions {
            write: WriteOptions {
                bypass_validation: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(guard.inner.baseline().as_ref().unwrap().conforms, None);
    let before = store.snapshot().commit;
    let result = update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:one>, <urn:two> }",
        &QueryOptions::default(),
    );
    let Err(Error::Rejected(rejected)) = result else {
        panic!("the current maxCount 1 must reject two links: {result:?}");
    };
    assert_eq!(rejected.summary.strategy, Strategy::Full);
    assert_eq!(store.snapshot().commit, before);
    assert_eq!(
        sparkles_core::sparql::query(
            store.snapshot(),
            "SELECT * { <urn:hub> <urn:link> ?o }",
            &QueryOptions::default()
        )
        .unwrap()
        .len(),
        0
    );
}

#[test]
fn a_bypassed_shapes_change_reloads_before_data_validation() {
    bypassed_shapes_change(false);
}

#[test]
fn a_grouped_bypassed_shapes_change_reloads_before_data_validation() {
    bypassed_shapes_change(true);
}

#[test]
fn dry_run_and_rejection_do_not_publish_reloaded_shapes() {
    let (_dir, store, guard) = graph_configured(false, GuardMode::Reject, BaselinePolicy::Strict);
    change_count(&store, "1", &bypass()).unwrap();
    let old = guard.shapes();
    let unrelated = update(
        &store,
        "INSERT DATA { GRAPH <urn:unrelated> { <urn:x> <urn:y> <urn:z> } }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        unrelated.commit.unwrap().validation.unwrap().status,
        GuardStatus::Skipped
    );
    assert_eq!(guard.inner.baseline().as_ref().unwrap().conforms, None);
    let head = store.snapshot().commit;
    let baseline = guard.inner.baseline();
    let before = serde_json::to_value(guard.status()).unwrap();
    let preview = update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:one>, <urn:two> }",
        &QueryOptions {
            write: WriteOptions {
                dry_run: Some(Default::default()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let Err(Error::DryRun(preview)) = preview else {
        panic!("expected preview");
    };
    let summary = preview.validation.unwrap();
    assert_eq!(
        (summary.status, summary.strategy),
        (GuardStatus::Rejected, Strategy::Full)
    );
    assert_eq!(serde_json::to_value(guard.status()).unwrap(), before);
    assert_eq!(store.snapshot().commit, head);
    assert!(Arc::ptr_eq(&old, &guard.shapes()));
    assert!(guard.inner.pending().is_empty());
    assert!(guard.inner.exact().is_none());
    let refused = update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:one>, <urn:two> }",
        &QueryOptions::default(),
    );
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    assert_eq!(
        serde_json::to_value(guard.inner.baseline()).unwrap(),
        serde_json::to_value(baseline).unwrap()
    );
    assert!(Arc::ptr_eq(&old, &guard.shapes()));
    assert!(guard.inner.pending().is_empty());
    let accepted = update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:one> }",
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        accepted.commit.unwrap().validation.unwrap().strategy,
        Strategy::Full
    );
    assert!(!Arc::ptr_eq(&old, &guard.shapes()));
    assert_eq!(
        guard.inner.baseline().as_ref().unwrap().conforms,
        Some(true)
    );
    assert!(matches!(
        update(
            &store,
            "INSERT DATA { <urn:hub> <urn:link> <urn:two> }",
            &QueryOptions::default()
        ),
        Err(Error::Rejected(_))
    ));
}

#[test]
fn a_refused_bypass_does_not_install_attempted_shapes() {
    for grouped in [false, true] {
        let (_dir, store, guard) =
            graph_configured(grouped, GuardMode::Reject, BaselinePolicy::Strict);
        let old = guard.shapes();
        let head = store.snapshot().commit;
        store.set_quota(Some(1)).unwrap();
        let refused = update(
            &store,
            "DELETE DATA { GRAPH <urn:shapes> { <urn:P> <http://www.w3.org/ns/shacl#maxCount> 2 } }; \
                 INSERT DATA { GRAPH <urn:shapes> { <urn:P> <http://www.w3.org/ns/shacl#maxCount> 1 ; \
                 <http://www.w3.org/ns/shacl#name> \"attempted\" } }",
            &bypass(),
        );
        assert!(
            matches!(refused, Err(Error::BudgetExceeded(_))),
            "{refused:?}"
        );
        assert_eq!(store.snapshot().commit, head);
        store.set_quota(None).unwrap();
        let accepted = update(
            &store,
            "INSERT DATA { <urn:hub> <urn:link> <urn:one>, <urn:two> }",
            &QueryOptions::default(),
        )
        .unwrap();
        assert_eq!(
            accepted.commit.unwrap().validation.unwrap().strategy,
            Strategy::Full
        );
        assert!(!Arc::ptr_eq(&old, &guard.shapes()));
        assert!(matches!(
            update(
                &store,
                "INSERT DATA { <urn:hub> <urn:link> <urn:three> }",
                &QueryOptions::default()
            ),
            Err(Error::Rejected(_))
        ));
    }
}

#[test]
fn malformed_bypassed_shapes_reject_data_but_allow_conforming_repair() {
    for mode in [GuardMode::Reject, GuardMode::Warn] {
        for policy in [BaselinePolicy::Strict, BaselinePolicy::Grandfather] {
            let (_dir, store, guard) = graph_configured(false, mode, policy);
            change_count(&store, "\"bad\"", &bypass()).unwrap();
            let old = guard.shapes();
            let head = store.snapshot().commit;
            let result = update(
                &store,
                "INSERT DATA { <urn:hub> <urn:link> <urn:one> }",
                &QueryOptions::default(),
            );
            let Err(Error::Rejected(rejected)) = result else {
                panic!("malformed schema must reject: {result:?}");
            };
            assert!(rejected.summary.shapes_error.is_some());
            assert_eq!(store.snapshot().commit, head);
            assert!(Arc::ptr_eq(&old, &guard.shapes()));
            assert!(guard.inner.pending().is_empty());
            let repaired = change_count(&store, "1", &QueryOptions::default()).unwrap();
            let summary = repaired.commit.unwrap().validation.unwrap();
            assert_eq!((summary.status, summary.blocking), (GuardStatus::Passed, 0));
            assert!(!Arc::ptr_eq(&old, &guard.shapes()));
            update(
                &store,
                "INSERT DATA { <urn:hub> <urn:link> <urn:one> }",
                &QueryOptions::default(),
            )
            .unwrap();
            let malformed_post = change_count(&store, "\"bad again\"", &QueryOptions::default());
            assert!(
                matches!(malformed_post, Err(Error::Rejected(_))),
                "{malformed_post:?}"
            );
        }
    }
}

#[test]
fn grandfather_malformed_pre_repair_marks_only_blocking_results_new() {
    for mode in [GuardMode::Reject, GuardMode::Warn] {
        let (_dir, store, guard) = graph_configured(false, mode, BaselinePolicy::Grandfather);
        update(
            &store,
            "INSERT DATA { <urn:hub> <urn:link> <urn:one>, <urn:two> }",
            &bypass(),
        )
        .unwrap();
        change_count(&store, "\"bad\"", &bypass()).unwrap();
        let old = guard.shapes();
        let head = store.snapshot().commit;
        let result = change_count(&store, "1", &QueryOptions::default());
        if mode == GuardMode::Reject {
            let Err(Error::Rejected(rejected)) = result else {
                panic!("unproven violation must reject: {result:?}");
            };
            assert_eq!(
                (rejected.summary.blocking, rejected.summary.introduced),
                (1, Some(1))
            );
            assert_eq!(store.snapshot().commit, head);
            assert!(Arc::ptr_eq(&old, &guard.shapes()));
            assert!(guard.inner.pending().is_empty());
        } else {
            let summary = result.unwrap().commit.unwrap().validation.unwrap();
            assert_eq!(
                (summary.status, summary.blocking, summary.introduced),
                (GuardStatus::Warned, 1, Some(1))
            );
            assert_eq!(store.snapshot().commit, head + 1);
            assert!(!Arc::ptr_eq(&old, &guard.shapes()));
        }
    }
}

#[test]
fn grandfather_shape_change_compares_authoritative_pre_shapes() {
    let (_dir, store, _guard) =
        graph_configured(false, GuardMode::Reject, BaselinePolicy::Grandfather);
    change_count(&store, "1", &bypass()).unwrap();
    update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:one>, <urn:two> }",
        &bypass(),
    )
    .unwrap();
    let checked = update(&store, "INSERT DATA { GRAPH <urn:shapes> { <urn:P> <http://www.w3.org/ns/shacl#name> \"existing limit\" } }", &QueryOptions::default()).unwrap();
    let summary = checked.commit.unwrap().validation.unwrap();
    assert_eq!(
        (summary.status, summary.blocking, summary.introduced),
        (GuardStatus::Passed, 1, Some(0))
    );
}

#[test]
fn a_pending_bypassed_shape_change_applies_before_publication() {
    use std::sync::{atomic::AtomicBool, mpsc};
    let (_dir, store, guard) = graph_configured(true, GuardMode::Reject, BaselinePolicy::Strict);
    let store = Arc::new(store);
    let head = store.snapshot().commit;
    let (hit_tx, hit) = mpsc::channel();
    let (go_tx, go) = mpsc::channel();
    let go = Mutex::new(go);
    let first = AtomicBool::new(true);
    let expired = Arc::new(AtomicBool::new(false));
    let timeout = expired.clone();
    store.set_failpoint(
        "group-sealed",
        Some(Arc::new(move |_| {
            if first.swap(false, Ordering::SeqCst) {
                let _ = hit_tx.send(());
                if go.lock().recv_timeout(Duration::from_secs(10)).is_err() {
                    timeout.store(true, Ordering::SeqCst);
                }
            }
        })),
    );
    let held = std::thread::spawn({
        let store = store.clone();
        move || {
            update(
                &store,
                "INSERT DATA { <urn:other> <urn:note> <urn:first> }",
                &QueryOptions::default(),
            )
        }
    });
    let mut bypassed = None;
    let mut accepted = None;
    let mut late = None;
    let completed = Arc::new(AtomicBool::new(false));
    let observed = (|| -> Result<_, String> {
        hit.recv_timeout(Duration::from_secs(10))
            .map_err(|e| format!("first seal: {e}"))?;
        let (tx, appended) = mpsc::channel();
        store.set_failpoint(
            "group-appended",
            Some(Arc::new(move |_| {
                if matches!(
                    std::thread::current().name(),
                    Some("shapes-bypass" | "shapes-accepted")
                ) {
                    let _ = tx.send(());
                }
            })),
        );
        bypassed = Some(
            std::thread::Builder::new()
                .name("shapes-bypass".into())
                .spawn({
                    let store = store.clone();
                    move || change_count(&store, "1", &bypass())
                })
                .map_err(|e| e.to_string())?,
        );
        appended
            .recv_timeout(Duration::from_secs(10))
            .map_err(|e| format!("bypass append: {e}"))?;
        let lower: Vec<_> = guard.inner.pending().iter().map(|p| p.seq).collect();
        accepted = Some(
            std::thread::Builder::new()
                .name("shapes-accepted".into())
                .spawn({
                    let store = store.clone();
                    move || {
                        update(
                            &store,
                            "INSERT DATA { <urn:hub> <urn:link> <urn:one> }",
                            &QueryOptions::default(),
                        )
                    }
                })
                .map_err(|e| e.to_string())?,
        );
        appended
            .recv_timeout(Duration::from_secs(10))
            .map_err(|e| format!("refreshed data append: {e}"))?;
        let refreshed = guard
            .inner
            .pending()
            .iter()
            .any(|p| p.seq == head + 3 && p.model.is_some());
        let rejected = guard.status().counters.rejected;
        let (tx, draining) = mpsc::channel();
        store.set_failpoint(
            "group-draining",
            Some(Arc::new(move |_| {
                if std::thread::current().name() == Some("shapes-late") {
                    let _ = tx.send(());
                }
            })),
        );
        late = Some(
            std::thread::Builder::new()
                .name("shapes-late".into())
                .spawn({
                    let store = store.clone();
                    let completed = completed.clone();
                    move || {
                        let r = update(
                            &store,
                            "INSERT DATA { <urn:hub> <urn:link> <urn:two> }",
                            &QueryOptions::default(),
                        );
                        completed.store(true, Ordering::SeqCst);
                        r
                    }
                })
                .map_err(|e| e.to_string())?,
        );
        draining
            .recv_timeout(Duration::from_secs(10))
            .map_err(|e| format!("late drain: {e}"))?;
        Ok((
            lower,
            refreshed,
            guard.status().counters.rejected - rejected,
            store.snapshot().commit,
            completed.load(Ordering::SeqCst),
        ))
    })();
    let _ = go_tx.send(());
    store.set_failpoint("group-sealed", None);
    store.set_failpoint("group-appended", None);
    store.set_failpoint("group-draining", None);
    let held = held.join();
    let bypassed = bypassed.map(|w| w.join());
    let accepted = accepted.map(|w| w.join());
    let late = late.map(|w| w.join());
    assert!(
        !expired.load(Ordering::SeqCst),
        "held fence exceeded deadline"
    );
    assert_eq!(observed.unwrap(), (vec![head + 1], true, 1, head, false));
    held.unwrap().unwrap();
    bypassed.unwrap().unwrap().unwrap();
    accepted.unwrap().unwrap().unwrap();
    assert!(matches!(late.unwrap().unwrap(), Err(Error::Rejected(_))));
    assert_eq!(store.snapshot().commit, head + 3);
    assert_eq!(
        guard.inner.baseline().as_ref().unwrap().conforms,
        Some(true)
    );
    assert!(guard.inner.pending().is_empty());
}

fn undecodable_shapes_row(snapshot: &Snapshot) -> Snapshot {
    use sparkles_core::index::Perm;
    let mut bad = snapshot.clone();
    let graph = bad.lookup_iri("urn:shapes").unwrap();
    let pred = bad.lookup_iri(crate::vocab::rdf::TYPE.as_str()).unwrap();
    let object = bad
        .lookup_iri(crate::vocab::sh::NODE_SHAPE.as_str())
        .unwrap();
    bad.delta.ins[Perm::Gspo.index()].insert(Perm::Gspo.to_key(&[
        Id::new(sparkles_core::id::Tag::Vocab, 1 << 40),
        pred,
        object,
        graph,
    ]));
    let err = crate::data::read_graph(&bad, Some("urn:shapes")).unwrap_err();
    assert!(err.to_string().contains("cannot decode quad"), "{err:#}");
    bad
}

fn shapes_read_failure(pre: bool) {
    let (_dir, store, guard) =
        graph_configured(false, GuardMode::Reject, BaselinePolicy::Grandfather);
    update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:one>, <urn:two> }",
        &bypass(),
    )
    .unwrap();
    let healthy = store.snapshot();
    let bad = Arc::new(undecodable_shapes_row(&healthy));
    let state = serde_json::to_value(guard.status()).unwrap();
    let loaded = guard.shapes();
    let opts = WriteOptions::default();
    let checked = guard.check(&Candidate {
        base: if pre { &bad } else { &healthy },
        view: if pre { healthy.clone() } else { bad.clone() },
        kind: CommitKind::Update,
        changes: Changes::Unknown,
        opts: &opts,
    });
    let err = checked.expect_err("a shapes read failure cannot validate");
    assert!(err.to_string().contains("cannot decode quad"), "{err}");
    assert_eq!(serde_json::to_value(guard.status()).unwrap(), state);
    assert!(Arc::ptr_eq(&loaded, &guard.shapes()));
    assert!(guard.inner.pending().is_empty());
    assert!(guard.inner.exact().is_none());
}

#[test]
fn post_shapes_read_failure_cannot_validate_an_empty_schema() {
    shapes_read_failure(false);
}

#[test]
fn pre_shapes_read_failure_is_not_unproven_parse_repair() {
    shapes_read_failure(true);
}

fn bypass_after_unpublished_validation(grouped: bool) {
    let (_dir, store, guard) = configured(grouped);
    let before = store.snapshot().commit;
    let seq = before + 1;
    store.set_quota(Some(1)).unwrap();
    let refused = update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:checked> }",
        &QueryOptions::default(),
    );
    assert!(
        matches!(refused, Err(Error::BudgetExceeded(_))),
        "{refused:?}"
    );
    assert_eq!(store.snapshot().commit, before);
    {
        let pending = guard.inner.pending();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].seq, seq);
        assert!(pending[0].exact.is_some());
        assert_eq!(pending[0].baseline.conforms, Some(true));
    }
    store.set_quota(Some(0)).unwrap();
    let bypasses = guard.status().counters.bypassed;
    let preview = update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:preview> }",
        &QueryOptions {
            write: WriteOptions {
                bypass_validation: true,
                dry_run: Some(sparkles_core::preview::DryRun::default()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert!(matches!(preview, Err(Error::DryRun(_))), "{preview:?}");
    assert_eq!(store.snapshot().commit, before);
    assert_eq!(guard.inner.pending().len(), 1);
    assert_eq!(guard.inner.pending()[0].seq, seq);
    assert_eq!(guard.status().counters.bypassed, bypasses);
    let bypassed = update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:unchecked1>, <urn:unchecked2> }",
        &QueryOptions {
            write: WriteOptions {
                bypass_validation: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(bypassed.commit.unwrap().commit.seq, seq);
    assert!(guard.inner.pending().is_empty());
    assert!(
        guard.inner.exact().is_none(),
        "bypassed state has no exact counts"
    );
    assert_eq!(guard.inner.baseline().as_ref().unwrap().conforms, None);
    let before_rejections = guard.status().counters.rejected;
    let refused = update(
        &store,
        "INSERT DATA { <urn:hub> <urn:link> <urn:next> }",
        &QueryOptions::default(),
    );
    let Err(Error::Rejected(rejected)) = refused else {
        panic!("the bypass introduced a maxCount violation: {refused:?}");
    };
    assert_eq!(rejected.summary.strategy, Strategy::Full);
    assert_eq!(guard.status().counters.rejected, before_rejections + 1);
}

#[test]
fn a_bypassed_commit_discards_validation_of_an_unpublished_write() {
    bypass_after_unpublished_validation(false);
}

#[test]
fn a_grouped_bypass_discards_validation_of_an_unpublished_write() {
    bypass_after_unpublished_validation(true);
}

#[test]
fn a_bypass_keeps_an_earlier_commit_pending_its_fence() {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    let (_dir, store, guard) = configured(true);
    let store = Arc::new(store);
    let seq = store.snapshot().commit + 1;
    let (sealed_tx, sealed) = mpsc::channel();
    let (release_tx, release) = mpsc::channel::<()>();
    let release = Mutex::new(release);
    let first = AtomicBool::new(true);
    store.set_failpoint(
        "group-sealed",
        Some(Arc::new(move |_| {
            if first.swap(false, Ordering::SeqCst) {
                sealed_tx.send(()).unwrap();
                release
                    .lock()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            }
        })),
    );
    let (appended_tx, appended) = mpsc::channel();
    store.set_failpoint(
        "group-appended",
        Some(Arc::new(move |_| appended_tx.send(()).unwrap())),
    );
    let checked = {
        let store = store.clone();
        std::thread::spawn(move || {
            update(
                &store,
                "INSERT DATA { <urn:hub> <urn:link> <urn:checked> }",
                &QueryOptions::default(),
            )
        })
    };
    appended.recv_timeout(Duration::from_secs(10)).unwrap();
    sealed.recv_timeout(Duration::from_secs(10)).unwrap();
    let bypassed = {
        let store = store.clone();
        std::thread::spawn(move || {
            update(
                &store,
                "INSERT DATA { <urn:hub> <urn:link> <urn:unchecked> }",
                &QueryOptions {
                    write: WriteOptions {
                        bypass_validation: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
        })
    };
    appended.recv_timeout(Duration::from_secs(10)).unwrap();
    // The earlier checked write is still legitimate and has not passed its fence.
    let pending: Vec<_> = guard.inner.pending().iter().map(|p| p.seq).collect();
    release_tx.send(()).unwrap();
    let checked = checked.join().unwrap().unwrap();
    let bypassed = bypassed.join().unwrap().unwrap();
    store.set_failpoint("group-sealed", None);
    store.set_failpoint("group-appended", None);
    assert_eq!(pending, vec![seq]);
    assert_eq!(checked.commit.unwrap().commit.seq, seq);
    assert_eq!(bypassed.commit.unwrap().commit.seq, seq + 1);
    assert!(guard.inner.pending().is_empty());
    assert!(guard.inner.exact().is_none());
    assert_eq!(guard.inner.baseline().as_ref().unwrap().conforms, None);
}

#[test]
fn read_config_preserves_io_error_type() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(CONFIG_FILE)).unwrap();
    let err = read_config(dir.path()).unwrap_err();
    let io = err
        .downcast_ref::<std::io::Error>()
        .expect("unreadable validation.json should preserve std::io::Error");
    assert_ne!(io.kind(), std::io::ErrorKind::NotFound);
}
