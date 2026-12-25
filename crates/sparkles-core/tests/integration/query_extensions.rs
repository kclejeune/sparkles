include!("../support/retained_rows_eq.rs");

include!("../support/panicking_payload.rs");

use oxrdf::{Literal, Term};
use sparkles_core::sparql::extensions::{
    ExtensionRegistry, ScalarContext, ScalarDescriptor, ScalarError, ScalarFunction, ScalarResult,
    Volatility,
};
use sparkles_core::sparql::{QueryOptions, explain, query};
use sparkles_core::store::{Store, StoreOptions};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

const IRI: &str = "urn:test:application";

fn options(callback: impl ScalarFunction) -> QueryOptions {
    let mut registry = ExtensionRegistry::builder();
    registry
        .register_scalar(ScalarDescriptor::new(IRI, 0..=128, callback).unwrap())
        .unwrap();
    QueryOptions {
        extensions: Some(registry.build()),
        ..Default::default()
    }
}

fn text(s: &str) -> ScalarResult {
    Ok(Literal::from(s).into())
}

fn bounded(f: impl FnOnce() + Send + 'static) {
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        send.send(outcome).unwrap();
    });
    let outcome = receive
        .recv_timeout(std::time::Duration::from_secs(4))
        .expect("engine callback reentrancy must terminate before waiting on its own writer");
    worker.join().unwrap();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

fn destruction_subprocess(name: &str, run: impl FnOnce()) {
    const CHILD: &str = "SPARKLES_QUERY_EXTENSIONS_THREAD_DESTRUCTION";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        run();
        return;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, name)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("thread-destruction child did not terminate");
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "thread-destruction child failed: {}\n{stdout}\n{stderr}",
        output.status,
    );
    assert!(
        stdout.contains(&format!("test {name} ... ok")) && stdout.contains("1 passed; 0 failed"),
        "thread-destruction child did not run `{name}`:\n{stdout}\n{stderr}",
    );
}

#[test]
fn a_thread_local_owner_can_snapshot_after_callback_tracking_cleanup() {
    destruction_subprocess(
        "query_extensions::a_thread_local_owner_can_snapshot_after_callback_tracking_cleanup",
        || {
            struct Owner {
                store: Arc<Store>,
                finished: Arc<AtomicBool>,
            }
            impl Drop for Owner {
                fn drop(&mut self) {
                    assert_eq!(self.store.snapshot().len(), 0);
                    self.finished.store(true, Ordering::SeqCst);
                }
            }
            thread_local! {
                static OWNER: std::cell::RefCell<Option<Owner>> = const { std::cell::RefCell::new(None) };
            }
            let finished = Arc::new(AtomicBool::new(false));
            let observed = finished.clone();
            std::thread::spawn(move || {
                // Register this owner before the first store snapshot initializes
                // callback-family bookkeeping, so it is destroyed after that key.
                OWNER.with(|owner| assert!(owner.borrow().is_none()));
                let store = Arc::new(Store::in_memory(StoreOptions::default()));
                assert_eq!(store.snapshot().len(), 0);
                OWNER.with(|owner| *owner.borrow_mut() = Some(Owner { store, finished }));
            })
            .join()
            .unwrap();
            assert!(observed.load(Ordering::SeqCst));
        },
    );
}

type FamilyObservation = Arc<parking_lot::Mutex<Option<Result<(), String>>>>;

fn observe_family_rejection<T, E: std::fmt::Display>(
    observation: &FamilyObservation,
    result: Result<T, E>,
) {
    const REFUSAL: &str = "nested operation on the callback's dataset family is forbidden";
    let outcome = match result {
        Err(error) => {
            let message = error.to_string();
            if message.contains(REFUSAL) {
                Ok(())
            } else {
                Err(format!("different error: {message}"))
            }
        }
        Ok(_) => Err("operation was accepted".into()),
    };
    *observation.lock() = Some(outcome);
}

fn assert_family_rejected(observation: &FamilyObservation, operation: &str) {
    let outcome = observation.lock();
    assert!(
        matches!(outcome.as_ref(), Some(Ok(()))),
        "{operation}: {outcome:?}"
    );
}

fn during_thread_destruction(make: impl FnOnce() -> Box<dyn FnOnce()> + Send + 'static) {
    struct Owner {
        action: Option<Box<dyn FnOnce()>>,
        finished: Arc<AtomicBool>,
    }
    impl Drop for Owner {
        fn drop(&mut self) {
            self.action.take().unwrap()();
            self.finished.store(true, Ordering::SeqCst);
        }
    }
    thread_local! {
        static OWNER: std::cell::RefCell<Option<Owner>> = const { std::cell::RefCell::new(None) };
    }
    let finished = Arc::new(AtomicBool::new(false));
    let observed = finished.clone();
    std::thread::spawn(move || {
        OWNER.with(|owner| assert!(owner.borrow().is_none()));
        let action = make();
        OWNER.with(|owner| {
            *owner.borrow_mut() = Some(Owner {
                action: Some(action),
                finished,
            })
        });
    })
    .join()
    .unwrap();
    assert!(observed.load(Ordering::SeqCst));
}

#[test]
fn late_callbacks_keep_snapshot_and_nested_family_restrictions() {
    destruction_subprocess(
        "query_extensions::late_callbacks_keep_snapshot_and_nested_family_restrictions",
        || {
            during_thread_destruction(|| {
                let a = Arc::new(Store::in_memory(StoreOptions::default()));
                let b = Arc::new(Store::in_memory(StoreOptions::default()));
                let snapshot = a.snapshot();
                let warm = options(|_: &ScalarContext<'_>, _: &[Term]| text("warm"));
                query(
                    snapshot.clone(),
                    &format!("SELECT (<{IRI}>() AS ?x) {{}}"),
                    &warm,
                )
                .unwrap();
                Box::new(move || {
                    let source = format!("SELECT (<{IRI}>() AS ?x) {{}}");
                    let safe_store = b.clone();
                    let safe_succeeded = Arc::new(AtomicBool::new(false));
                    let safe_observation = safe_succeeded.clone();
                    let safe = options(move |_: &ScalarContext<'_>, _: &[Term]| {
                        safe_observation.store(
                            query(safe_store.snapshot(), "ASK {}", &Default::default())
                                .is_ok_and(|result| result.boolean),
                            Ordering::SeqCst,
                        );
                        text("safe")
                    });
                    let result = query(a.snapshot(), &source, &safe).unwrap();
                    assert!(safe_succeeded.load(Ordering::SeqCst));
                    assert_eq!(
                        result.row(0).unwrap().values()[0],
                        Some(Literal::from("safe").into())
                    );

                    let captured_store = a.clone();
                    let captured_snapshot = snapshot.clone();
                    let snapshot_panicked = Arc::new(AtomicBool::new(false));
                    let panic_observation = snapshot_panicked.clone();
                    let sticky: FamilyObservation = Default::default();
                    let sticky_observation = sticky.clone();
                    let captured: FamilyObservation = Default::default();
                    let captured_observation = captured.clone();
                    let active = options(move |context: &ScalarContext<'_>, _: &[Term]| {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            captured_store.snapshot()
                        }));
                        panic_observation.store(result.is_err(), Ordering::SeqCst);
                        // Record the sticky family error before the next attempt can
                        // set it. Assertions must run outside the dispatch boundary.
                        observe_family_rejection(&sticky_observation, context.check());
                        observe_family_rejection(
                            &captured_observation,
                            query(captured_snapshot.clone(), "ASK {}", &Default::default()),
                        );
                        text("suppressed")
                    });
                    let result = query(a.snapshot(), &source, &active);
                    assert!(snapshot_panicked.load(Ordering::SeqCst));
                    assert_family_rejected(&sticky, "snapshot sticky state");
                    assert_family_rejected(&captured, "active captured snapshot");
                    assert!(result.is_err());

                    let captured_snapshot = snapshot.clone();
                    let nested_store = b.clone();
                    let nested_source = source.clone();
                    let nested_snapshot: FamilyObservation = Default::default();
                    let nested_query: FamilyObservation = Default::default();
                    let snapshot_observation = nested_snapshot.clone();
                    let query_observation = nested_query.clone();
                    let outer = options(move |_: &ScalarContext<'_>, _: &[Term]| {
                        let forbidden = captured_snapshot.clone();
                        let observation = snapshot_observation.clone();
                        let inner = options(move |_: &ScalarContext<'_>, _: &[Term]| {
                            observe_family_rejection(
                                &observation,
                                query(forbidden.clone(), "ASK {}", &Default::default()),
                            );
                            text("inner suppressed")
                        });
                        observe_family_rejection(
                            &query_observation,
                            query(nested_store.snapshot(), &nested_source, &inner),
                        );
                        text("outer suppressed")
                    });
                    let result = query(a.snapshot(), &source, &outer);
                    assert_family_rejected(&nested_snapshot, "nested captured snapshot");
                    assert_family_rejected(&nested_query, "nested query sticky state");
                    assert!(result.is_err());
                    assert!(
                        query(a.snapshot(), "ASK {}", &Default::default())
                            .unwrap()
                            .boolean
                    );
                    safe_succeeded.store(false, Ordering::SeqCst);
                    assert!(query(a.snapshot(), &source, &safe).is_ok());
                    assert!(safe_succeeded.load(Ordering::SeqCst));
                })
            });
        },
    );
}

#[test]
fn a_writer_retained_by_a_tls_owner_keeps_its_family_and_sticky_failure() {
    destruction_subprocess(
        "query_extensions::a_writer_retained_by_a_tls_owner_keeps_its_family_and_sticky_failure",
        || {
            during_thread_destruction(|| {
                static WRITER_STORE: std::sync::OnceLock<Store> = std::sync::OnceLock::new();
                let writer_store =
                    WRITER_STORE.get_or_init(|| Store::in_memory(StoreOptions::default()));
                let other = Arc::new(Store::in_memory(StoreOptions::default()));
                let mut transaction = writer_store.write();
                let subject = transaction
                    .intern(&oxrdf::NamedNode::new_unchecked("urn:pending").into())
                    .unwrap();
                let predicate = transaction
                    .intern(&oxrdf::NamedNode::new_unchecked("urn:p").into())
                    .unwrap();
                let object = transaction.intern(&Literal::from(1).into()).unwrap();
                transaction
                    .insert([
                        subject,
                        predicate,
                        object,
                        sparkles_core::id::Id::DEFAULT_GRAPH,
                    ])
                    .unwrap();
                Box::new(move || {
                    let refusal: FamilyObservation = Default::default();
                    let observation = refusal.clone();
                    let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| {
                        observe_family_rejection(
                            &observation,
                            writer_store.try_write_with(
                                sparkles_core::commit::CommitKind::Transaction,
                                sparkles_core::guard::WriteOptions {
                                    no_wait: true,
                                    ..Default::default()
                                },
                            ),
                        );
                        text("suppressed")
                    });
                    let result = query(
                        other.snapshot(),
                        &format!("SELECT (<{IRI}>() AS ?x) {{}}"),
                        &opts,
                    );
                    assert_family_rejected(&refusal, "retained writer refusal");
                    assert!(result.is_err());
                    assert!(
                        transaction.commit().is_err(),
                        "suppressed callback failure reached the retained writer"
                    );
                    assert_eq!(
                        writer_store.snapshot().len(),
                        0,
                        "the staged insert was rolled back"
                    );
                    let recovered = writer_store.write();
                    recovered.commit().unwrap();
                })
            });
        },
    );
}

#[test]
fn a_late_captured_property_view_preserves_visibility_and_family_rejection() {
    use sparkles_core::sparql::extensions::{
        ArgumentShape, PropertyContext, PropertyDescriptor, PropertyFunction, PropertyInput,
        PropertyPosition, PropertyRow, PropertyStream,
    };
    destruction_subprocess(
        "query_extensions::a_late_captured_property_view_preserves_visibility_and_family_rejection",
        || {
            during_thread_destruction(|| {
                struct ReadView {
                    snapshot: Arc<sparkles_core::store::Snapshot>,
                    seen: Arc<AtomicUsize>,
                    refusal: FamilyObservation,
                }
                struct Empty;
                impl PropertyStream for Empty {
                    fn next(
                        &mut self,
                        _: &PropertyContext<'_>,
                    ) -> Result<Option<PropertyRow>, ScalarError> {
                        Ok(None)
                    }
                }
                impl PropertyFunction for ReadView {
                    fn open<'q>(
                        &self,
                        context: PropertyContext<'q>,
                        _: PropertyInput,
                    ) -> Result<Box<dyn PropertyStream + 'q>, ScalarError> {
                        let mut scan = context.view().scan(None, None, None)?;
                        let mut count = 0;
                        while let Some(batch) = scan.next_batch()? {
                            count += batch.triples().len();
                        }
                        self.seen.store(count, Ordering::SeqCst);
                        // Record the direct result after the nested view guards
                        // return. Dispatch must not turn an assertion into refusal.
                        observe_family_rejection(
                            &self.refusal,
                            query(self.snapshot.clone(), "ASK {}", &Default::default()),
                        );
                        Ok(Box::new(Empty))
                    }
                }
                let store = Arc::new(Store::in_memory(StoreOptions::default()));
                sparkles_core::sparql::update::update(&store,
                "INSERT DATA { GRAPH <urn:visible> { <urn:v> <urn:p> 1 } GRAPH <urn:hidden> { <urn:h> <urn:p> 2 } }",
                &Default::default()).unwrap();
                let snapshot = store.snapshot();
                let seen = Arc::new(AtomicUsize::new(0));
                let refusal: FamilyObservation = Default::default();
                let mut registry = ExtensionRegistry::builder();
                registry
                    .register_property(
                        PropertyDescriptor::new(
                            "urn:late:view",
                            ArgumentShape::Term,
                            ArgumentShape::Term,
                            vec![],
                            vec![PropertyPosition::Object(0)],
                            ReadView {
                                snapshot,
                                seen: seen.clone(),
                                refusal: refusal.clone(),
                            },
                        )
                        .unwrap(),
                    )
                    .unwrap();
                let opts = QueryOptions {
                    extensions: Some(registry.build()),
                    default_graph_uris: vec!["urn:visible".into()],
                    ..Default::default()
                };
                Box::new(move || {
                    let result = query(
                        store.snapshot(),
                        "ASK { <urn:input> <urn:late:view> ?out }",
                        &opts,
                    );
                    assert_eq!(seen.load(Ordering::SeqCst), 1);
                    assert_family_rejected(&refusal, "property captured snapshot");
                    assert!(result.is_err());
                    assert_eq!(store.snapshot().len(), 2);
                })
            });
        },
    );
}

#[test]
fn registry_identity_validation_and_builtin_collisions() {
    let callback = |_: &ScalarContext<'_>, _: &[Term]| text("ok");
    assert!(ScalarDescriptor::new("relative", 0..=0, callback).is_err());
    assert!(ScalarDescriptor::new(IRI, 0..=129, callback).is_err());
    let mut builder = ExtensionRegistry::builder();
    for iri in [
        "http://www.w3.org/2001/XMLSchema#string",
        "http://www.w3.org/2005/xpath-functions#substring",
        sparkles_core::sparql::catalog::extension_aggregates()[0].as_str(),
    ] {
        assert!(
            builder
                .register_scalar(ScalarDescriptor::new(iri, 0..=0, callback).unwrap())
                .is_err(),
            "{iri}"
        );
    }
    builder
        .register_scalar(ScalarDescriptor::new(IRI, 0..=0, callback).unwrap())
        .unwrap();
    assert!(
        builder
            .register_scalar(ScalarDescriptor::new(IRI, 0..=0, callback).unwrap())
            .is_err()
    );
    let first = builder.build();
    assert_ne!(
        first.identity(),
        ExtensionRegistry::builder().build().identity()
    );
    assert_eq!(first.identity(), first.clone().identity());
}

#[test]
fn independent_registries_and_prepared_runs_keep_callbacks_isolated() {
    let store = Arc::new(Store::in_memory(StoreOptions::default()));
    let parsed = Arc::new(
        sparkles_core::sparql::parse_query(&format!("SELECT (<{IRI}>() AS ?x) {{}}"), None, &[])
            .unwrap(),
    );
    let workers = ["first", "second"].map(|expected| {
        let store = store.clone();
        let parsed = parsed.clone();
        std::thread::spawn(move || {
            let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| text(expected));
            for _ in 0..8 {
                let result =
                    sparkles_core::sparql::execute_query(store.snapshot(), &parsed, &opts, 0.0)
                        .unwrap();
                assert_eq!(
                    result.row(0).unwrap().values()[0],
                    Some(Literal::from(expected).into())
                );
            }
        })
    });
    for worker in workers {
        worker.join().unwrap();
    }
}

struct Lifetime(Arc<AtomicUsize>);
impl Drop for Lifetime {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
impl ScalarFunction for Lifetime {
    fn call(&self, _: &ScalarContext<'_>, _: &[Term]) -> ScalarResult {
        text("kept")
    }
}

#[test]
fn result_owns_registry_until_closed() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let store = Store::in_memory(StoreOptions::default());
    let opts = options(Lifetime(dropped.clone()));
    let result = query(
        store.snapshot(),
        &format!("SELECT (<{IRI}>() AS ?x) {{}}"),
        &opts,
    )
    .unwrap();
    drop(opts);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    assert_eq!(
        result.row(0).unwrap().values()[0],
        Some(Literal::from("kept").into())
    );
    drop(result);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn expression_errors_arity_unbound_and_short_circuit() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let mut builder = ExtensionRegistry::builder();
    builder
        .register_scalar(
            ScalarDescriptor::new(IRI, 1..=1, move |_: &ScalarContext<'_>, _: &[Term]| {
                count.fetch_add(1, Ordering::SeqCst);
                Err(ScalarError::Expression)
            })
            .unwrap(),
        )
        .unwrap();
    let opts = QueryOptions {
        extensions: Some(builder.build()),
        ..Default::default()
    };
    let store = Store::in_memory(StoreOptions::default());
    let result = query(
        store.snapshot(),
        &format!(
            "SELECT ?a ?b ?c ?d ?e ?f ?g ?h {{
      BIND(<{IRI}>() AS ?a) BIND(<{IRI}>(?missing) AS ?b)
      BIND(IF(true, 7, <{IRI}>(1)) AS ?c)
      BIND(COALESCE(8, <{IRI}>(1)) AS ?d)
      BIND(false && <{IRI}>(1) AS ?e) BIND(true || <{IRI}>(1) AS ?f)
      BIND(<{IRI}>(1) AS ?g) BIND(<urn:unknown>(1) AS ?h)
    }}"
        ),
        &opts,
    )
    .unwrap();
    let rows = result.rows().unwrap();
    let row = &rows.row(0).unwrap().values();
    assert!(row[0].is_none() && row[1].is_none() && row[6].is_none() && row[7].is_none());
    assert_eq!(row[2], Some(Literal::from(7).into()));
    assert_eq!(row[3], Some(Literal::from(8).into()));
    assert_eq!(row[4], Some(Literal::from(false).into()));
    assert_eq!(row[5], Some(Literal::from(true).into()));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let result = query(
        store.snapshot(),
        &format!("SELECT ?x {{VALUES ?x {{1 2}} FILTER(<{IRI}>(?x))}}"),
        &opts,
    )
    .unwrap();
    assert!(result.is_empty());
}

#[test]
fn callback_terms_preserve_rdf12_and_cannot_forge_blank_nodes() {
    let store = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(&store, "INSERT DATA { _:stored <urn:p> \"bonjour\"@fr . <urn:s> <urn:t> <<( _:stored <urn:p> \"x\" )>> }", &Default::default()).unwrap();
    let opts = options(|_: &ScalarContext<'_>, args: &[Term]| Ok(args[0].clone()));
    let result = query(
        store.snapshot(),
        &format!("SELECT ?x ?y {{?s ?p ?x BIND(<{IRI}>(?x) AS ?y)}}"),
        &opts,
    )
    .unwrap();
    for row in result.rows().unwrap() {
        assert_eq!(row.values()[0], row.values()[1]);
    }
    let result = query(
        store.snapshot(),
        &format!("SELECT ?s ?y {{?s <urn:p> ?x BIND(<{IRI}>(?s) AS ?y)}}"),
        &opts,
    )
    .unwrap();
    let stored = result.row(0).unwrap().values()[0].clone().unwrap();
    assert_eq!(Some(stored.clone()), result.row(0).unwrap().values()[1]);
    let forged = stored.clone();
    let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| Ok(forged.clone()));
    let result = query(
        store.snapshot(),
        &format!("SELECT (<{IRI}>() AS ?x) {{}}"),
        &opts,
    )
    .unwrap();
    assert_ne!(result.row(0).unwrap().values()[0], Some(stored));
    assert!(matches!(
        &result.row(0).unwrap().values()[0],
        Some(Term::BlankNode(_))
    ));
}

#[test]
fn unused_registry_preserves_plans_and_does_not_invoke_callbacks() {
    let store = Store::in_memory(StoreOptions::default());
    let opts = options(|_: &ScalarContext<'_>, _: &[Term]| panic!("unused registry invoked"));
    let anonymous = regex::Regex::new("[0-9a-f]{16,32}").unwrap();
    for source in [
        "SELECT ?x {VALUES ?x {1 2} FILTER(?x > 1)}",
        "ASK {VALUES ?x {1}}",
        "SELECT (COUNT(*) AS ?n) {?s ?p ?o}",
    ] {
        let plain = explain(store.snapshot(), source, &Default::default()).unwrap();
        let registered = explain(store.snapshot(), source, &opts).unwrap();
        assert_eq!(
            anonymous.replace_all(&plain.0, "anonymous"),
            anonymous.replace_all(&registered.0, "anonymous")
        );
        assert_eq!(
            anonymous.replace_all(&serde_json::to_string(&plain.1).unwrap(), "anonymous"),
            anonymous.replace_all(&serde_json::to_string(&registered.1).unwrap(), "anonymous")
        );
        assert_retained_rows_eq!(
            query(store.snapshot(), source, &Default::default())
                .unwrap()
                .rows()
                .unwrap(),
            query(store.snapshot(), source, &opts)
                .unwrap()
                .rows()
                .unwrap()
        );
    }
}

#[test]
fn callbacks_are_never_sampled_cached_or_reused_per_distinct_value() {
    let store = Store::in_memory(StoreOptions::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(Literal::from(true).into())
    });
    let values = "1 ".repeat(2048);
    let source = format!("SELECT ?x {{VALUES ?x {{{values}}} FILTER(<{IRI}>(?x))}}");
    explain(store.snapshot(), &source, &opts).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    for _ in 0..2 {
        assert_eq!(query(store.snapshot(), &source, &opts).unwrap().len(), 2048);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4096);
    let source =
        format!("SELECT ?x {{VALUES ?x {{1 1 1}} FILTER EXISTS {{ FILTER(<{IRI}>(?x)) }} }}");
    assert_eq!(query(store.snapshot(), &source, &opts).unwrap().len(), 3);
    assert_eq!(calls.load(Ordering::SeqCst), 4099);
}

#[test]
fn dynamic_registered_targets_keep_callback_guards_and_multiplicity() {
    let store = Store::in_memory(StoreOptions::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let opts = options(move |_: &ScalarContext<'_>, args: &[Term]| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(args[0].clone())
    });
    for name in [
        "http://www.w3.org/2005/xpath-functions#apply",
        "http://jena.apache.org/ARQ/function#eval",
    ] {
        for target in [format!("<{IRI}>"), "?f".into()] {
            let source = format!(
                "SELECT (<{name}>({target}, 'ok') AS ?v) {{ VALUES ?f {{ <{IRI}> <{IRI}> }} }}"
            );
            explain(store.snapshot(), &source, &opts).unwrap();
            for _ in 0..2 {
                let result = query(store.snapshot(), &source, &opts).unwrap();
                assert_eq!(result.len(), 2);
                assert_eq!(
                    result.row(0).unwrap().values()[0],
                    Some(Literal::from("ok").into())
                );
            }
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 16);
}

struct BadCardinality;
impl ScalarFunction for BadCardinality {
    fn call(&self, _: &ScalarContext<'_>, _: &[Term]) -> ScalarResult {
        text("unused")
    }
    fn call_batch(&self, _: &ScalarContext<'_>, _: &[Vec<Term>]) -> Vec<ScalarResult> {
        Vec::new()
    }
}

#[test]
fn protocol_panics_and_execution_errors_abort_all_result_shapes() {
    let store = Store::in_memory(StoreOptions::default());
    for opts in [
        options(BadCardinality),
        options(|_: &ScalarContext<'_>, _: &[Term]| panic!("private panic content")),
        options(|_: &ScalarContext<'_>, _: &[Term]| Err(ScalarError::Execution("failure".into()))),
    ] {
        for source in [
            format!("SELECT ?x {{BIND(COALESCE(<{IRI}>(), 1) AS ?x)}}"),
            format!("ASK {{FILTER(<{IRI}>())}}"),
            format!("CONSTRUCT {{<urn:s> <urn:p> ?x}} {{BIND(<{IRI}>() AS ?x)}}"),
            format!("SELECT ?x {{VALUES ?x {{1}} FILTER(<{IRI}>())}}"),
        ] {
            assert!(query(store.snapshot(), &source, &opts).is_err(), "{source}");
        }
        let source = format!(
            "INSERT DATA {{<urn:s> <urn:before> 1}}; INSERT {{<urn:s> <urn:after> ?x}} WHERE {{BIND(COALESCE(<{IRI}>(), 1) AS ?x)}}"
        );
        assert!(sparkles_core::sparql::update::update(&store, &source, &opts).is_err());
        assert!(
            query(store.snapshot(), "SELECT * {?s ?p ?o}", &Default::default())
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn a_panicking_payload_of_a_scalar_call_is_an_execution_error() {
    let store = Store::in_memory(StoreOptions::default());
    let opts =
        options(|_: &ScalarContext<'_>, _: &[Term]| -> ScalarResult { panic_with_payload() });
    // COALESCE cannot turn the fatal failure into a value
    let source = format!("SELECT ?x {{BIND(COALESCE(<{IRI}>(), 1) AS ?x)}}");
    let error = query(store.snapshot(), &source, &opts).err().unwrap();
    assert!(
        error
            .to_string()
            .contains("application function execution error: callback panicked"),
        "{error}"
    );
    let source = format!(
        "INSERT DATA {{<urn:s> <urn:before> 1}}; INSERT {{<urn:s> <urn:after> ?x}} WHERE {{BIND(<{IRI}>() AS ?x)}}"
    );
    assert!(sparkles_core::sparql::update::update(&store, &source, &opts).is_err());
    assert!(
        query(store.snapshot(), "SELECT * {?s ?p ?o}", &Default::default())
            .unwrap()
            .is_empty()
    );
    // the failed call left no callback frame that would refuse later work on the store
    let safe = options(|_: &ScalarContext<'_>, _: &[Term]| text("safe"));
    let source = format!("SELECT (<{IRI}>() AS ?x) {{}}");
    assert_eq!(
        query(store.snapshot(), &source, &safe)
            .unwrap()
            .row(0)
            .unwrap()
            .values()[0],
        Some(Literal::from("safe").into())
    );
}

#[test]
fn cancellation_and_suppressed_budget_failure_are_sticky() {
    let store = Store::in_memory(StoreOptions::default());
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = cancelled.clone();
    let mut opts = options(move |ctx: &ScalarContext<'_>, _: &[Term]| {
        cancel.store(true, Ordering::SeqCst);
        let _ = ctx.check();
        text("ignored")
    });
    opts.cancel = Some(cancelled);
    assert!(matches!(
        query(
            store.snapshot(),
            &format!("ASK {{FILTER(<{IRI}>())}}"),
            &opts
        ),
        Err(sparkles_core::Error::Cancelled)
    ));
    let mut opts = options(|ctx: &ScalarContext<'_>, _: &[Term]| {
        let _ = ctx.charge(4096);
        text("ignored")
    });
    opts.max_memory_bytes = Some(1024);
    assert!(matches!(
        query(
            store.snapshot(),
            &format!("SELECT ?x {{BIND(COALESCE(<{IRI}>(), 1) AS ?x)}}"),
            &opts
        ),
        Err(sparkles_core::Error::BudgetExceeded(_))
    ));
}

#[test]
fn same_family_callback_operations_fail_under_a_transaction_and_recover() {
    for operation in 0..7 {
        bounded(move || {
            let store = Arc::new(Store::in_memory(StoreOptions::default()));
            let captured = store.clone();
            let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| {
                // Catching an infallible API's private refusal cannot clear the fatal flag.
                let _ =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match operation {
                        0 => {
                            captured.head_commit();
                        }
                        1 => {
                            captured.snapshot();
                        }
                        2 => {
                            let _ = captured.write();
                        }
                        3 => {
                            let _ =
                                captured.clone_to_memory(&Default::default(), Default::default());
                        }
                        4 => {
                            let _ = captured.create_branch("child", &Default::default());
                        }
                        5 => {
                            let _ = captured
                                .materialized_backup_capture("captured", &Default::default());
                        }
                        _ => {
                            let _ = captured.preview_merge("main", "main", &Default::default());
                        }
                    }));
                text("suppressed")
            });
            let transaction = store.write();
            let result = query(
                Arc::new(transaction.view()),
                &format!("SELECT (<{IRI}>() AS ?x) {{}}"),
                &opts,
            );
            assert!(result.is_err(), "operation {operation}");
            drop(transaction);
            sparkles_core::sparql::update::update(
                &store,
                "INSERT DATA {<urn:s> <urn:p> 1}",
                &Default::default(),
            )
            .unwrap();
        });
    }
}

#[test]
fn held_other_family_is_inherited_by_callback_workers() {
    bounded(|| {
        let a = Store::in_memory(StoreOptions::default());
        let b = Arc::new(Store::in_memory(StoreOptions::default()));
        let captured = b.clone();
        let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| {
            let _ = captured.try_write_with(
                sparkles_core::commit::CommitKind::Transaction,
                Default::default(),
            );
            text("suppressed")
        });
        let held = b.write();
        // Large enough to execute the scalar expression on rayon callback workers.
        let source = format!(
            "SELECT ?x {{VALUES ?n {{{}}} BIND(<{IRI}>() AS ?x)}}",
            "1 ".repeat(20_000)
        );
        assert!(query(a.snapshot(), &source, &opts).is_err());
        drop(held);
        let _recovered = b.write();
    });
}

#[test]
fn unrelated_unheld_family_query_remains_safe() {
    bounded(|| {
        let a = Store::in_memory(StoreOptions::default());
        let b = Arc::new(Store::in_memory(StoreOptions::default()));
        let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| {
            assert!(
                query(b.snapshot(), "ASK {}", &Default::default())
                    .unwrap()
                    .boolean
            );
            text("safe")
        });
        assert_eq!(
            query(
                a.snapshot(),
                &format!("SELECT (<{IRI}>() AS ?x) {{}}"),
                &opts
            )
            .unwrap()
            .row(0)
            .unwrap()
            .values()[0],
            Some(Literal::from("safe").into())
        );
    });
}

#[test]
fn stable_context_and_explain_metadata() {
    let store = Store::in_memory(StoreOptions::default());
    let mut descriptor =
        ScalarDescriptor::new(IRI, 0..=0, |ctx: &ScalarContext<'_>, _: &[Term]| {
            text(&ctx.timestamp().to_string())
        })
        .unwrap();
    descriptor.volatility = Volatility::Stable;
    descriptor.description = Some("application secret not serialized".into());
    let mut builder = ExtensionRegistry::builder();
    builder.register_scalar(descriptor).unwrap();
    let opts = QueryOptions {
        extensions: Some(builder.build()),
        ..Default::default()
    };
    let source = format!("SELECT (<{IRI}>() AS ?a) (<{IRI}>() AS ?b) {{}}");
    let result = query(store.snapshot(), &source, &opts).unwrap();
    assert_eq!(
        result.row(0).unwrap().values()[0],
        result.row(0).unwrap().values()[1]
    );
    let info =
        serde_json::to_string(&explain(store.snapshot(), &source, &opts).unwrap().1).unwrap();
    assert!(info.contains("scalar Stable") && info.contains("singleton batch"));
    assert!(!info.contains("application secret"));
}

#[test]
fn suppressed_transaction_update_failure_cannot_commit_prior_mutations() {
    let store = Store::in_memory(StoreOptions::default());
    let opts = options(BadCardinality);
    let mut transaction = store.write();
    let source = format!(
        "INSERT DATA {{<urn:s> <urn:before> 1}}; INSERT {{<urn:s> <urn:after> ?x}} WHERE {{BIND(<{IRI}>() AS ?x)}}"
    );
    assert!(sparkles_core::sparql::update::update_in(&mut transaction, &source, &opts).is_err());
    assert!(transaction.commit().is_err());
    assert!(
        query(store.snapshot(), "SELECT * {?s ?p ?o}", &Default::default())
            .unwrap()
            .is_empty()
    );
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA {<urn:s> <urn:p> 1}",
        &Default::default(),
    )
    .unwrap();
}

#[test]
fn filter_sampling_and_filter_movement_do_not_invoke_or_drop_callbacks() {
    let store = Store::in_memory(StoreOptions::default());
    let triples: String = (0..64)
        .map(|n| format!("<urn:s{n}> <urn:p> {n} . "))
        .collect();
    sparkles_core::sparql::update::update(
        &store,
        &format!("INSERT DATA {{{triples}}}"),
        &Default::default(),
    )
    .unwrap();
    for volatility in [
        Volatility::Immutable,
        Volatility::Stable,
        Volatility::Volatile,
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut descriptor =
            ScalarDescriptor::new(IRI, 1..=1, move |_: &ScalarContext<'_>, _: &[Term]| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(Literal::from(true).into())
            })
            .unwrap();
        descriptor.volatility = volatility;
        let mut builder = ExtensionRegistry::builder();
        builder.register_scalar(descriptor).unwrap();
        let opts = QueryOptions {
            extensions: Some(builder.build()),
            ..Default::default()
        };
        let source = format!("SELECT (COUNT(*) AS ?n) {{?s <urn:p> ?x FILTER(<{IRI}>(?x))}}");
        explain(store.snapshot(), &source, &opts).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            query(store.snapshot(), &source, &opts)
                .unwrap()
                .row(0)
                .unwrap()
                .values()[0],
            Some(Literal::from(64).into())
        );
        assert_eq!(calls.load(Ordering::SeqCst), 64);
        calls.store(0, Ordering::SeqCst);
        // Filtering after BIND must not move ahead of the volatile call.
        let source =
            format!("SELECT ?x {{?s <urn:p> ?x BIND(<{IRI}>(?x) AS ?called) FILTER(?x = 1)}}");
        assert_eq!(query(store.snapshot(), &source, &opts).unwrap().len(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 64);
        calls.store(0, Ordering::SeqCst);
        let source = format!("SELECT ?x {{?s <urn:p> ?x FILTER(false && <{IRI}>(?x))}}");
        assert!(query(store.snapshot(), &source, &opts).unwrap().is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn invalid_and_oversized_callback_terms_are_fatal() {
    let store = Store::in_memory(StoreOptions::default());
    let opts = options(|_: &ScalarContext<'_>, _: &[Term]| {
        Ok(oxrdf::NamedNode::new_unchecked("relative").into())
    });
    assert!(
        query(
            store.snapshot(),
            &format!("SELECT ?x {{BIND(COALESCE(<{IRI}>(), 1) AS ?x)}}"),
            &opts
        )
        .is_err()
    );
    let opts =
        options(|_: &ScalarContext<'_>, _: &[Term]| Ok(Literal::from("x".repeat(1 << 20)).into()));
    assert!(
        query(
            store.snapshot(),
            &format!("ASK {{FILTER(<{IRI}>())}}"),
            &opts
        )
        .is_err()
    );
    let opts = options(|_: &ScalarContext<'_>, args: &[Term]| Ok(args[0].clone()));
    let source = format!("SELECT (<{IRI}>(\"{}\") AS ?x) {{}}", "x".repeat(1 << 20));
    assert!(query(store.snapshot(), &source, &opts).is_err());
}

#[test]
fn nested_callback_workers_inherit_ancestor_families_and_fatal_state() {
    bounded(|| {
        let a = Arc::new(Store::in_memory(StoreOptions::default()));
        let b = Arc::new(Store::in_memory(StoreOptions::default()));
        let a_callback = a.clone();
        let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| {
            let captured = a_callback.clone();
            let nested = options(move |_: &ScalarContext<'_>, _: &[Term]| {
                let _ = captured.try_write_with(
                    sparkles_core::commit::CommitKind::Transaction,
                    Default::default(),
                );
                text("suppressed")
            });
            let source = format!(
                "SELECT ?x {{VALUES ?n {{{}}} BIND(<{IRI}>() AS ?x)}}",
                "1 ".repeat(20_000)
            );
            let _ = query(b.snapshot(), &source, &nested);
            text("also suppressed")
        });
        let transaction = a.write();
        assert!(
            query(
                Arc::new(transaction.view()),
                &format!("SELECT (<{IRI}>() AS ?x) {{}}"),
                &opts
            )
            .is_err()
        );
        assert!(transaction.commit().is_err());
        let _recovered = a.write();
    });
}

#[test]
fn branch_and_main_share_callback_family_identity() {
    bounded(|| {
        let main = Arc::new(Store::in_memory(StoreOptions::default()));
        main.create_branch("other", &Default::default()).unwrap();
        let branch = main.branch("other").unwrap().shared().unwrap();
        let captured = main.clone();
        let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| {
            let _ = captured.try_write_with(
                sparkles_core::commit::CommitKind::Transaction,
                Default::default(),
            );
            text("suppressed")
        });
        assert!(
            query(
                branch.snapshot(),
                &format!("SELECT (<{IRI}>() AS ?x) {{}}"),
                &opts
            )
            .is_err()
        );
    });
}

#[test]
fn callback_composite_literals_cannot_forge_stored_blank_nodes() {
    let store = Store::in_memory(StoreOptions::default());
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA {_:stored <urn:p> 1}",
        &Default::default(),
    )
    .unwrap();
    let stored = query(
        store.snapshot(),
        "SELECT ?s {?s <urn:p> 1}",
        &Default::default(),
    )
    .unwrap()
    .row(0)
    .unwrap()
    .values()[0]
        .clone()
        .unwrap();
    let Term::BlankNode(node) = &stored else {
        panic!("expected blank node");
    };
    let forged = Literal::new_typed_literal(
        format!("[_:{}]", node.as_str()),
        oxrdf::NamedNode::new_unchecked(sparkles_core::sparql::cdt::LIST),
    );
    let opts = options(move |_: &ScalarContext<'_>, _: &[Term]| Ok(forged.clone().into()));
    let source = format!(
        "SELECT (<http://w3id.org/awslabs/neptune/SPARQL-CDTs/get>(<{IRI}>(), 1) AS ?x) {{}}"
    );
    let result = query(store.snapshot(), &source, &opts).unwrap();
    assert!(matches!(
        result.row(0).unwrap().values()[0],
        Some(Term::BlankNode(_))
    ));
    assert_ne!(result.row(0).unwrap().values()[0], Some(stored));
}

#[test]
fn topk_does_not_duplicate_first_key_or_skip_later_callback_keys() {
    let store = Store::in_memory(StoreOptions::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let opts = options(move |_: &ScalarContext<'_>, args: &[Term]| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(args[0].clone())
    });
    let values: String = (0..64).map(|n| format!("{n} ")).collect();
    for keys in [format!("<{IRI}>(?x) ?x"), format!("?x <{IRI}>(?x)")] {
        let source = format!("SELECT ?x {{VALUES ?x {{{values}}}}} ORDER BY {keys} LIMIT 1");
        let result = query(store.snapshot(), &source, &opts).unwrap();
        assert_eq!(
            result.row(0).unwrap().values()[0],
            Some(Literal::from(0).into())
        );
        assert_eq!(calls.swap(0, Ordering::SeqCst), 64);
    }
}
