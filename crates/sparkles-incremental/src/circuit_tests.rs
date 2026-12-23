use super::*;
use sparkles_core::sparql::{QueryOptions, parse_query, update};

struct CircuitHookGuard;

impl Drop for CircuitHookGuard {
    fn drop(&mut self) {
        CIRCUIT_TEST_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

fn set_circuit_test_hook(cb: impl FnMut(CircuitTestPhase) + 'static) -> CircuitHookGuard {
    CIRCUIT_TEST_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(cb));
    });
    CircuitHookGuard
}

fn enable_evidence_policy_for_test(store: &Store, output_iri: &str) {
    use sparkles_core::evidence::{ClaimKind, ConflictMode, Policy, Settings};
    use sparkles_core::managed::{OwnerEntry, OwnerKind};

    let settings = Settings {
        enabled: true,
        source_records: vec!["urn:ev:sources".to_string()],
        proposals: vec!["urn:ev:proposals".to_string()],
        decisions: vec!["urn:ev:decisions".to_string()],
        supports: vec!["urn:ev:supports".to_string()],
        projections: vec![output_iri.to_string()],
        policies: [(
            "p".to_string(),
            Policy {
                version: 1,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: Vec::new(),
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec!["urn:ev:sources".to_string(), "urn:ev:proposals".to_string()],
                decisions: "urn:ev:decisions".to_string(),
                supports: "urn:ev:supports".to_string(),
                output: output_iri.to_string(),
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let canonical = settings.canonical(&Control::none()).unwrap();
    let bytes = canonical.bytes().to_vec();
    store
        .enable_managed(
            OwnerKind::Evidence,
            OwnerEntry::for_settings(1, settings.managed_graphs(), &bytes),
            &bytes,
        )
        .unwrap();
}

#[test]
fn no_policy_circuit_build_and_advance_pin_sampled_evidence_across_expression_and_recompute_evaluation()
 {
    use crate::compile::compile;
    use sparkles_core::access::triples::{Caller, Limits, Protection, Rule, TripleRules};
    use sparkles_core::access::{GraphAccess, GraphRule, Graphs};

    const PUBLIC: &str = "urn:public";
    const OUTPUT: &str = "urn:ev:accepted";
    let query = format!(
        "SELECT ?k WHERE {{ \
                GRAPH <{PUBLIC}> {{ ?k <urn:p> ?v }} \
                FILTER EXISTS {{ GRAPH <{OUTPUT}> {{ <urn:release> <urn:affectedBy> <urn:cve-1> }} }} \
            }}"
    );
    let parsed = parse_query(&query, None, &[]).unwrap();

    // 1. `Circuit::build` on the no-policy fast path: publishing an Evidence policy
    //    between sampling and `Pass::ctx()` expression evaluation must NOT leak the
    //    newly published policy into `Pass::ctx` (`GraphAccess::masked`), while
    //    `circuit.snap` stays unpinned for drift detection.
    {
        let store = Arc::new(Store::in_memory(
            sparkles_core::store::StoreOptions::default(),
        ));
        update::update(
            &store,
            &format!(
                "INSERT DATA {{ \
                        GRAPH <{PUBLIC}> {{ <urn:k1> <urn:p> 1 }} \
                        GRAPH <{OUTPUT}> {{ <urn:release> <urn:affectedBy> <urn:cve-1> }} \
                    }}"
            ),
            &Default::default(),
        )
        .unwrap();
        let access = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new([PUBLIC, OUTPUT], &[])),
            Graphs::none(),
        ));
        let compiled = compile(&parsed, None).unwrap();
        let mut circuit = Circuit::new(compiled, Some(access));
        let s = Arc::clone(&store);
        let mut fired = false;
        let _guard = set_circuit_test_hook(move |phase| {
            if phase == CircuitTestPhase::AfterBuildSample && !fired {
                fired = true;
                enable_evidence_policy_for_test(&s, OUTPUT);
            }
        });
        circuit.build(store.snapshot(), &Control::none()).unwrap();
        assert_eq!(
            circuit.result.total(),
            1,
            "build must evaluate FILTER EXISTS under its sampled no-policy state"
        );
        assert_eq!(circuit.evidence_key(), None);
        assert_eq!(circuit.managed_generation(), 0);
        let stored_snap = circuit.snap.as_ref().expect("stored snapshot");
        assert!(
            !sparkles_core::view_contract::bridge::snapshot_has_pinned_evidence(stored_snap),
            "stored circuit snapshot must remain unpinned for live drift detection"
        );
        let (live_gen, live_key) = stored_snap.evidence_visibility_stamp();
        assert!(live_gen > 0 && live_key.is_some());
    }

    // 2. Incremental `Circuit::advance_charged` on the no-policy fast path: publishing
    //    an Evidence policy between sampling and `Pass::ctx()` must keep the delta
    //    pass pinned to the sampled no-policy state and leave `circuit.snap` unpinned.
    {
        let store = Arc::new(Store::in_memory(
            sparkles_core::store::StoreOptions::default(),
        ));
        update::update(
            &store,
            &format!(
                "INSERT DATA {{ \
                        GRAPH <{PUBLIC}> {{ <urn:k1> <urn:p> 1 }} \
                        GRAPH <{OUTPUT}> {{ <urn:release> <urn:affectedBy> <urn:cve-1> }} \
                    }}"
            ),
            &Default::default(),
        )
        .unwrap();
        let access = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new([PUBLIC, OUTPUT], &[])),
            Graphs::none(),
        ));
        let compiled = compile(&parsed, None).unwrap();
        let mut circuit = Circuit::new(compiled, Some(access));
        circuit.build(store.snapshot(), &Control::none()).unwrap();
        let prev_seq = store.head_commit().seq;
        assert_eq!(circuit.result.total(), 1);

        update::update(
            &store,
            &format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ <urn:k2> <urn:p> 2 }} }}"),
            &Default::default(),
        )
        .unwrap();
        let delta = DeltaSet::read(&store, prev_seq, &Control::none());
        let s = Arc::clone(&store);
        let mut fired = false;
        let _guard = set_circuit_test_hook(move |phase| {
            if phase == CircuitTestPhase::AfterAdvanceSample && !fired {
                fired = true;
                enable_evidence_policy_for_test(&s, OUTPUT);
            }
        });
        match circuit.advance(&delta, &Control::none()).unwrap() {
            Advance::Changed(rows) => assert_eq!(rows.len(), 1),
            Advance::Skipped => {
                panic!("incremental advance must emit Changed, got Skipped")
            }
            Advance::Reset(_) => {
                panic!("incremental advance must retain sampled no-policy state, got Reset")
            }
        }
        assert_eq!(circuit.result.total(), 2);
        let stored_snap = circuit.snap.as_ref().expect("stored snapshot");
        assert!(!sparkles_core::view_contract::bridge::snapshot_has_pinned_evidence(stored_snap));
        let (live_gen, live_key) = stored_snap.evidence_visibility_stamp();
        assert!(live_gen > 0 && live_key.is_some());
    }

    // 3. Whole-query `Circuit::advance_charged` (`whole == true` via data-dependent
    //    triple protection): publishing an Evidence policy between sampling and
    //    `Pass::evaluate()` recompute must retain the sampled no-policy state while
    //    leaving `circuit.snap` unpinned for drift detection.
    {
        let store = Arc::new(Store::in_memory(
            sparkles_core::store::StoreOptions::default(),
        ));
        update::update(
            &store,
            &format!(
                "INSERT DATA {{ \
                        GRAPH <{PUBLIC}> {{ <urn:k1> <urn:p> 1 }} \
                        GRAPH <{OUTPUT}> {{ <urn:release> <urn:affectedBy> <urn:cve-1> }} \
                    }}"
            ),
            &Default::default(),
        )
        .unwrap();
        let access = Arc::new(GraphAccess::with_triples(
            Graphs::Only(GraphRule::new([PUBLIC, OUTPUT], &[])),
            Graphs::none(),
            TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: "hide-other".into(),
                        predicates: Some(vec!["urn:other".into()]),
                        classes: None,
                        subclasses: false,
                        graphs: Some(Graphs::Only(GraphRule::new([PUBLIC], &[]))),
                        pattern: Some("?s <urn:neverMatches> ?o".into()),
                        prefixes: Default::default(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller::default(),
                limits: Limits::default(),
            },
        ));
        let whole = super::super::runtime::whole_reason(Some(&access));
        assert!(whole.is_some());
        let compiled = compile(&parsed, whole).unwrap();
        let mut circuit = Circuit::new(compiled, Some(access));
        circuit.build(store.snapshot(), &Control::none()).unwrap();
        let prev_seq = store.head_commit().seq;
        assert_eq!(circuit.result.total(), 1);

        update::update(
            &store,
            &format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ <urn:k2> <urn:p> 2 }} }}"),
            &Default::default(),
        )
        .unwrap();
        let delta = DeltaSet::read(&store, prev_seq, &Control::none());
        let s = Arc::clone(&store);
        let mut fired = false;
        let _guard = set_circuit_test_hook(move |phase| {
            if phase == CircuitTestPhase::AfterAdvanceSample && !fired {
                fired = true;
                enable_evidence_policy_for_test(&s, OUTPUT);
            }
        });
        match circuit.advance(&delta, &Control::none()).unwrap() {
            Advance::Changed(rows) => assert_eq!(rows.len(), 1),
            Advance::Skipped => {
                panic!("whole-query advance must emit Changed, got Skipped")
            }
            Advance::Reset(_) => {
                panic!("whole-query advance must retain sampled no-policy state, got Reset")
            }
        }
        assert_eq!(circuit.result.total(), 2);
        let stored_snap = circuit.snap.as_ref().expect("stored snapshot");
        assert!(!sparkles_core::view_contract::bridge::snapshot_has_pinned_evidence(stored_snap));
        let (live_gen, live_key) = stored_snap.evidence_visibility_stamp();
        assert!(live_gen > 0 && live_key.is_some());
    }
}

#[test]
fn published_term_keys_have_one_credit_until_the_last_owner() {
    let store = Store::in_memory(Default::default());
    let text = format!(
        r#"SELECT ?key WHERE {{ BIND(UCASE("{}") AS ?key) }}"#,
        "a".repeat(128 << 10)
    );
    let query = sparkles_core::sparql::parse_query(&text, None, &[]).unwrap();
    let mut c = Circuit::new(super::super::compile::compile(&query, None).unwrap(), None);
    let pool = QueryPool::new(8 << 20);
    c.set_pool(Some(pool.clone()), None);
    let snap = store.snapshot();
    c.build(snap, &Control::none()).unwrap();
    let published = Arc::new(AtomicU64::new(0));
    c.set_version_pool(Some(published)).unwrap();
    drop(c.drain_retired());
    assert!(c.terms.bytes() > 64 << 10);
    assert_eq!(
        c.budget.live_credit() + c.published_bytes(),
        c.bytes(),
        "the same key was charged twice"
    );
    let version = c.version.clone().unwrap();
    c.set_version_pool(None).unwrap();
    drop(c.drain_retired());
    drop(c);
    assert!(pool.granted() > 64 << 10);
    drop(version);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn root_absorbs_long_property_path_witness_without_an_effective_copy() {
    let store = Store::in_memory(sparkles_core::store::StoreOptions::default());
    let mut seed = String::from("INSERT DATA { ");
    for i in 0..128 {
        seed.push_str(&format!("<urn:n{i}> <urn:step> <urn:n{}> . ", i + 1));
    }
    seed.push('}');
    update::update(&store, &seed, &QueryOptions::default()).unwrap();
    let query = parse_query(
        "SELECT * WHERE { <urn:n0> <urn:step>+ <urn:n128> }",
        None,
        &[],
    )
    .unwrap();
    let compiled = || super::super::compile::compile(&query, None).unwrap();
    let mode = Provenance::why();
    let mut source = Circuit::new(compiled(), None);
    source.set_provenance(mode).unwrap();
    source.build(store.snapshot(), &Control::none()).unwrap();
    let (_, _, Some(ann)) = source.raw_annotations().pop().unwrap() else {
        panic!("the property path must produce a WHY annotation");
    };
    let witness_bytes = 128 * std::mem::size_of::<prov::Atom>();
    assert_eq!(ann.report(1).witnesses[0].len(), 128);

    let mut target = Circuit::new(compiled(), None);
    target.set_provenance(mode).unwrap();
    let input_bytes = ann.bytes() + std::mem::size_of::<(Row, i64, prov::Ann)>() as u64;
    target.set_local_limit(Some(
        input_bytes + super::super::ops::annotation_growth(&target.ann, &[], &ann),
    ));
    let mut input = target.budget.scratch_lease();
    input.try_set(input_bytes).unwrap();
    let row: Row = Box::default();
    let change = Some(vec![(row.clone(), 1, ann)]);
    let largest = crate::test_alloc::record_largest(|| {
        target.absorb_budgeted(change, None).unwrap();
    });
    assert_eq!(target.annotation(&row).unwrap().witnesses[0].len(), 128);
    assert!(
        largest < witness_bytes,
        "absorption allocated a {largest}-byte buffer"
    );
}

#[test]
fn build_and_decode_pre_admit_published_version_before_allocating() {
    use sparkles_core::error::BudgetKind;
    use std::sync::atomic::Ordering;

    let store = Store::in_memory(sparkles_core::store::StoreOptions::default());
    let mut nt = String::new();
    for i in 0..2000 {
        nt.push_str(&format!(
            "<urn:s{i:04}> <urn:p> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
        ));
    }
    store
        .load(&[sparkles_core::io::Source::from_bytes(
            nt.into_bytes(),
            sparkles_core::io::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    // Project 16 columns so the published flat `ViewTable::ids` buffer (2000 * 16 * 8
    // = 256 KiB) is strictly larger than every allocation made while building or
    // decoding the mutable circuit state, and so `self.result + version_bytes` exceeds
    // the transient mutable-pass peak (including `Window::diff`'s scratch on the
    // ordered query) allowing `steady - 1` to reach publication admission.
    let queries = [
        (
            "SELECT ?s ?o (?o AS ?c2) (?o AS ?c3) (?o AS ?c4) (?o AS ?c5) (?o AS ?c6) (?o AS ?c7) (?o AS ?c8) (?o AS ?c9) \
                 ?u10 ?u11 ?u12 ?u13 ?u14 ?u15 \
                 WHERE { ?s <urn:p> ?o }",
            false,
        ),
        (
            "SELECT ?s ?o ?u2 ?u3 ?u4 ?u5 ?u6 ?u7 ?u8 ?u9 ?u10 ?u11 ?u12 ?u13 ?u14 ?u15 \
                 WHERE { ?s <urn:p> ?o } ORDER BY ?o LIMIT 2000",
            true,
        ),
    ];
    let table_ids_bytes = 2000 * 16 * std::mem::size_of::<Id>();

    for (text, expect_ordered_window) in queries {
        let parsed = parse_query(text, None, &[]).unwrap();
        let compiled = || super::super::compile::compile(&parsed, None).unwrap();

        for with_version_pool in [false, true] {
            let pool = QueryPool::new(16 << 20);
            let published = with_version_pool.then(|| Arc::new(AtomicU64::new(0)));
            let mut reference = Circuit::new(compiled(), None);
            assert_eq!(
                reference
                    .root
                    .result_window()
                    .is_some_and(|(w, _)| w.positions),
                expect_ordered_window,
                "unexpected ordered-window shape for `{text}`"
            );
            reference.set_pool(Some(pool.clone()), Some(pool.work_parent()));
            reference.set_version_pool(published.clone()).unwrap();
            reference.build(snap.clone(), &Control::none()).unwrap();
            assert_eq!(reference.version_publish_attempts, 1);
            assert_eq!(reference.version_allocs, 1);
            let steady = reference.bytes();
            let version_bytes = reference.version_bytes();
            assert!(
                version_bytes as usize >= table_ids_bytes,
                "version_bytes ({version_bytes}) must cover flat ViewTable::ids ({table_ids_bytes})"
            );
            if let Some(counter) = &published {
                let expected = reference.version.as_ref().unwrap().published_bytes();
                assert!(expected >= table_ids_bytes as u64);
                assert_eq!(counter.load(Ordering::Relaxed), expected);
            }
            let body = reference.encode(&snap).unwrap();
            drop(reference);
            assert_eq!(pool.granted(), 0);
            if let Some(counter) = &published {
                assert_eq!(counter.load(Ordering::Relaxed), 0);
            }

            // Measure decoded steady bytes directly, since ordered checkpoint decode can
            // retain a different window capacity or omit sort keys compared to build.
            let mut decoded_ref = Circuit::new(compiled(), None);
            decoded_ref.set_pool(Some(pool.clone()), Some(pool.work_parent()));
            decoded_ref.set_version_pool(published.clone()).unwrap();
            decoded_ref.decode(&body, &snap).unwrap();
            assert_eq!(decoded_ref.version_publish_attempts, 1);
            assert_eq!(decoded_ref.version_allocs, 1);
            let decoded_steady = decoded_ref.bytes();
            let decoded_version_bytes = decoded_ref.version_bytes();
            assert!(
                decoded_version_bytes as usize >= table_ids_bytes,
                "decoded version_bytes ({decoded_version_bytes}) must cover flat ViewTable::ids ({table_ids_bytes})"
            );
            if let Some(counter) = &published {
                let expected = decoded_ref.version.as_ref().unwrap().published_bytes();
                assert_eq!(counter.load(Ordering::Relaxed), expected);
            }
            drop(decoded_ref);
            assert_eq!(pool.granted(), 0);
            if let Some(counter) = &published {
                assert_eq!(counter.load(Ordering::Relaxed), 0);
            }

            // Control: build at the exact steady ceiling succeeds.
            let mut exact_build = Circuit::new(compiled(), None);
            exact_build.set_pool(Some(pool.clone()), Some(pool.work_parent()));
            exact_build.set_version_pool(published.clone()).unwrap();
            exact_build.max_memory_bytes = Some(steady);
            exact_build.build(snap.clone(), &Control::none()).unwrap();
            assert_eq!(exact_build.version_publish_attempts, 1);
            assert_eq!(exact_build.version_allocs, 1);
            if let Some(counter) = &published {
                assert_eq!(
                    counter.load(Ordering::Relaxed),
                    exact_build.version.as_ref().unwrap().published_bytes()
                );
            }
            drop(exact_build);
            assert_eq!(pool.granted(), 0);
            if let Some(counter) = &published {
                assert_eq!(counter.load(Ordering::Relaxed), 0);
            }

            // 1. Build 1 byte below steady fits the mutable pass, reaches publication
            //    admission, and refuses before allocating `ViewTable::ids`.
            let mut tight_build = Circuit::new(compiled(), None);
            tight_build.set_pool(Some(pool.clone()), Some(pool.work_parent()));
            tight_build.set_version_pool(published.clone()).unwrap();
            tight_build.max_memory_bytes = Some(steady - 1);
            let mut build_res = Ok(());
            let build_largest = crate::test_alloc::record_largest(|| {
                build_res = tight_build.build(snap.clone(), &Control::none());
            });
            assert!(
                matches!(
                    build_res,
                    Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
                ),
                "build 1 byte below steady must refuse publication with Memory: {build_res:?}"
            );
            assert_eq!(
                tight_build.version_publish_attempts, 1,
                "build must reach publication admission before refusing for `{text}` (version_pool={with_version_pool})"
            );
            assert_eq!(
                tight_build.version_allocs, 0,
                "build must refuse publication before entering version allocation for `{text}`"
            );
            assert!(
                build_largest < table_ids_bytes,
                "build allocated {build_largest} bytes (>= ViewTable::ids {table_ids_bytes}) before refusing publication for `{text}`"
            );
            assert!(tight_build.version.is_none());
            if let Some(counter) = &published {
                assert_eq!(counter.load(Ordering::Relaxed), 0);
            }
            drop(tight_build);
            assert_eq!(pool.granted(), 0);

            // Control: decode at the exact publication ceiling succeeds.
            let exact_decode_limit = body.len() as u64 + decoded_steady;
            let mut exact_decode = Circuit::new(compiled(), None);
            exact_decode.set_pool(Some(pool.clone()), Some(pool.work_parent()));
            exact_decode.set_version_pool(published.clone()).unwrap();
            exact_decode.max_memory_bytes = Some(exact_decode_limit);
            exact_decode.decode(&body, &snap).unwrap();
            assert_eq!(exact_decode.version_publish_attempts, 1);
            assert_eq!(exact_decode.version_allocs, 1);
            if let Some(counter) = &published {
                assert_eq!(
                    counter.load(Ordering::Relaxed),
                    exact_decode.version.as_ref().unwrap().published_bytes()
                );
            }
            drop(exact_decode);
            assert_eq!(pool.granted(), 0);
            if let Some(counter) = &published {
                assert_eq!(counter.load(Ordering::Relaxed), 0);
            }

            // 2. Decode 1 byte below publication total fits `body` + mutable state +
            //    reader IDs, reaches publication admission, and refuses before allocating
            //    `ViewTable::ids`.
            let decode_limit = exact_decode_limit - 1;
            let mut tight_decode = Circuit::new(compiled(), None);
            tight_decode.set_pool(Some(pool.clone()), Some(pool.work_parent()));
            tight_decode.set_version_pool(published.clone()).unwrap();
            tight_decode.max_memory_bytes = Some(decode_limit);
            let mut decode_res = Ok(());
            let decode_largest = crate::test_alloc::record_largest(|| {
                decode_res = tight_decode.decode(&body, &snap);
            });
            assert!(
                matches!(
                    decode_res,
                    Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
                ),
                "decode 1 byte below publication total must refuse with Memory: {decode_res:?}"
            );
            assert_eq!(
                tight_decode.version_publish_attempts, 1,
                "decode must reach publication admission before refusing for `{text}` (version_pool={with_version_pool})"
            );
            assert_eq!(
                tight_decode.version_allocs, 0,
                "decode must refuse publication before entering version allocation for `{text}`"
            );
            assert!(
                decode_largest < table_ids_bytes,
                "decode allocated {decode_largest} bytes (>= ViewTable::ids {table_ids_bytes}) before refusing publication for `{text}`"
            );
            assert!(tight_decode.version.is_none());
            if let Some(counter) = &published {
                assert_eq!(counter.load(Ordering::Relaxed), 0);
            }
            drop(tight_decode);
            assert_eq!(pool.granted(), 0);

            // 3. Shared QueryPool ceiling 1 byte below steady fits mutable state + pass
            //    scratch, reaches publication admission, and refuses with ServerMemory
            //    before allocating `ViewTable::ids`.
            let tight_pool = QueryPool::new(steady - 1);
            let mut pool_build = Circuit::new(compiled(), None);
            pool_build.set_pool(Some(tight_pool.clone()), Some(tight_pool.work_parent()));
            pool_build.set_version_pool(published.clone()).unwrap();
            let mut pool_res = Ok(());
            let pool_largest = crate::test_alloc::record_largest(|| {
                pool_res = pool_build.build(snap.clone(), &Control::none());
            });
            assert!(
                matches!(
                    pool_res,
                    Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory
                ),
                "build against tight QueryPool must refuse publication with ServerMemory: {pool_res:?}"
            );
            assert_eq!(
                pool_build.version_publish_attempts, 1,
                "pooled build must reach publication admission before refusing for `{text}` (version_pool={with_version_pool})"
            );
            assert_eq!(
                pool_build.version_allocs, 0,
                "pooled build must refuse publication before entering version allocation for `{text}`"
            );
            assert!(
                pool_largest < table_ids_bytes,
                "pooled build allocated {pool_largest} bytes (>= ViewTable::ids {table_ids_bytes}) before refusing publication for `{text}`"
            );
            if let Some(counter) = &published {
                assert_eq!(counter.load(Ordering::Relaxed), 0);
            }
            drop(pool_build);
            assert_eq!(tight_pool.granted(), 0);

            // 4. Shared QueryPool ceiling 1 byte below decoded publication total reaches
            //    publication admission and refuses with ServerMemory before allocating.
            let tight_decode_pool = QueryPool::new(decode_limit);
            let mut pool_decode = Circuit::new(compiled(), None);
            pool_decode.set_pool(
                Some(tight_decode_pool.clone()),
                Some(tight_decode_pool.work_parent()),
            );
            pool_decode.set_version_pool(published.clone()).unwrap();
            let mut pool_decode_res = Ok(());
            let pool_decode_largest = crate::test_alloc::record_largest(|| {
                pool_decode_res = pool_decode.decode(&body, &snap);
            });
            assert!(
                matches!(
                    pool_decode_res,
                    Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory
                ),
                "decode against tight QueryPool must refuse publication with ServerMemory: {pool_decode_res:?}"
            );
            assert_eq!(
                pool_decode.version_publish_attempts, 1,
                "pooled decode must reach publication admission before refusing for `{text}` (version_pool={with_version_pool})"
            );
            assert_eq!(
                pool_decode.version_allocs, 0,
                "pooled decode must refuse publication before entering version allocation for `{text}`"
            );
            assert!(
                pool_decode_largest < table_ids_bytes,
                "pooled decode allocated {pool_decode_largest} bytes (>= ViewTable::ids {table_ids_bytes}) before refusing publication for `{text}`"
            );
            if let Some(counter) = &published {
                assert_eq!(counter.load(Ordering::Relaxed), 0);
            }
            drop(pool_decode);
            assert_eq!(tight_decode_pool.granted(), 0);
        }
    }
}

#[test]
fn wide_empty_projection_stays_within_publication_ceiling() {
    use sparkles_core::error::BudgetKind;
    use std::fmt::Write;
    use std::sync::atomic::Ordering;

    const WIDTH: usize = 2048;
    let mut text = String::from("SELECT");
    for i in 0..WIDTH {
        write!(&mut text, " ?c{i:04}").unwrap();
    }
    text.push_str(" WHERE { <urn:missing> <urn:p> ?c0000 }");

    let store = Store::in_memory(sparkles_core::store::StoreOptions::default());
    let snap = store.snapshot();
    let parsed = parse_query(&text, None, &[]).unwrap();
    let compiled = || super::super::compile::compile(&parsed, None).unwrap();
    let col_slots_bytes = WIDTH * std::mem::size_of::<String>();

    for with_version_pool in [false, true] {
        let wide_pool = QueryPool::new(16 << 20);
        let published = with_version_pool.then(|| Arc::new(AtomicU64::new(0)));

        let mut reference = Circuit::new(compiled(), None);
        reference.set_pool(Some(wide_pool.clone()), Some(wide_pool.work_parent()));
        reference.set_version_pool(published.clone()).unwrap();
        reference.build(snap.clone(), &Control::none()).unwrap();
        assert_eq!(reference.version_publish_attempts, 1);
        assert_eq!(reference.version_allocs, 1);
        assert!(reference.result.is_empty());
        assert!(reference.terms.is_empty());
        assert_eq!(reference.root.schema.len(), WIDTH);
        let steady = reference.bytes();
        let version_bytes = reference.version_bytes();
        assert_eq!(
            steady, version_bytes,
            "wide empty projection must have no mutable row or term bytes"
        );
        assert!(
            version_bytes as usize >= col_slots_bytes,
            "version_bytes ({version_bytes}) must cover column slots ({col_slots_bytes})"
        );
        if let Some(counter) = &published {
            assert_eq!(
                counter.load(Ordering::Relaxed),
                reference.version.as_ref().unwrap().published_bytes()
            );
        }
        let body = reference.encode(&snap).unwrap();
        drop(reference);
        assert_eq!(wide_pool.granted(), 0);
        if let Some(counter) = &published {
            assert_eq!(counter.load(Ordering::Relaxed), 0);
        }

        // Build at the exact publication ceiling: only one column slot array is allocated,
        // so live heap peak stays within a small fixed overhead of the admitted ceiling
        // rather than spiking by a second `WIDTH * size_of::<String>()` slot array (~48 KiB).
        const FIXED_OVERHEAD: usize = 512;
        assert!(col_slots_bytes > FIXED_OVERHEAD * 32);
        let build_pool = QueryPool::new(steady);
        let mut ceil_build = Circuit::new(compiled(), None);
        ceil_build.set_pool(Some(build_pool.clone()), Some(build_pool.work_parent()));
        ceil_build.set_version_pool(published.clone()).unwrap();
        ceil_build.max_memory_bytes = Some(steady);
        let mut build_res = Ok(());
        let build_peak = crate::test_alloc::record_peak_live(|| {
            build_res = ceil_build.build(snap.clone(), &Control::none());
        });
        build_res.unwrap();
        assert_eq!(ceil_build.version_publish_attempts, 1);
        assert_eq!(ceil_build.version_allocs, 1);
        assert!(
            build_peak <= steady as usize + FIXED_OVERHEAD,
            "wide empty build peak live bytes ({build_peak}) exceeded admitted ceiling ({steady}) + {FIXED_OVERHEAD} (version_pool={with_version_pool})"
        );
        if let Some(counter) = &published {
            assert_eq!(
                counter.load(Ordering::Relaxed),
                ceil_build.version.as_ref().unwrap().published_bytes()
            );
        }
        drop(ceil_build);
        assert_eq!(build_pool.granted(), 0);
        if let Some(counter) = &published {
            assert_eq!(counter.load(Ordering::Relaxed), 0);
        }

        // Checkpoint decode at the exact publication ceiling stays within the admitted
        // publication bytes as well.
        let decode_ceiling = body.len() as u64 + steady;
        let decode_pool = QueryPool::new(decode_ceiling);
        let mut ceil_decode = Circuit::new(compiled(), None);
        ceil_decode.set_pool(Some(decode_pool.clone()), Some(decode_pool.work_parent()));
        ceil_decode.set_version_pool(published.clone()).unwrap();
        ceil_decode.max_memory_bytes = Some(decode_ceiling);
        let mut decode_res = Ok(());
        let decode_peak = crate::test_alloc::record_peak_live(|| {
            decode_res = ceil_decode.decode(&body, &snap);
        });
        decode_res.unwrap();
        assert_eq!(ceil_decode.version_publish_attempts, 1);
        assert_eq!(ceil_decode.version_allocs, 1);
        assert!(
            decode_peak <= steady as usize + FIXED_OVERHEAD,
            "wide empty decode peak live bytes ({decode_peak}) exceeded admitted ceiling ({steady}) + {FIXED_OVERHEAD} (version_pool={with_version_pool})"
        );
        if let Some(counter) = &published {
            assert_eq!(
                counter.load(Ordering::Relaxed),
                ceil_decode.version.as_ref().unwrap().published_bytes()
            );
        }
        drop(ceil_decode);
        assert_eq!(decode_pool.granted(), 0);
        if let Some(counter) = &published {
            assert_eq!(counter.load(Ordering::Relaxed), 0);
        }

        // 1 byte below the ceiling refuses at publication admission before allocating the
        // column slot array (both local limit and shared QueryPool, for build and decode).
        let mut tight_build = Circuit::new(compiled(), None);
        tight_build.set_pool(Some(wide_pool.clone()), Some(wide_pool.work_parent()));
        tight_build.set_version_pool(published.clone()).unwrap();
        tight_build.max_memory_bytes = Some(steady - 1);
        let mut tight_build_res = Ok(());
        let tight_build_largest = crate::test_alloc::record_largest(|| {
            tight_build_res = tight_build.build(snap.clone(), &Control::none());
        });
        assert!(matches!(
            tight_build_res,
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));
        assert_eq!(tight_build.version_publish_attempts, 1);
        assert_eq!(tight_build.version_allocs, 0);
        assert!(tight_build_largest < col_slots_bytes);
        if let Some(counter) = &published {
            assert_eq!(counter.load(Ordering::Relaxed), 0);
        }
        drop(tight_build);
        assert_eq!(wide_pool.granted(), 0);

        let mut tight_decode = Circuit::new(compiled(), None);
        tight_decode.set_pool(Some(wide_pool.clone()), Some(wide_pool.work_parent()));
        tight_decode.set_version_pool(published.clone()).unwrap();
        tight_decode.max_memory_bytes = Some(decode_ceiling - 1);
        let mut tight_decode_res = Ok(());
        let tight_decode_largest = crate::test_alloc::record_largest(|| {
            tight_decode_res = tight_decode.decode(&body, &snap);
        });
        assert!(matches!(
            tight_decode_res,
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ));
        assert_eq!(tight_decode.version_publish_attempts, 1);
        assert_eq!(tight_decode.version_allocs, 0);
        assert!(tight_decode_largest < col_slots_bytes);
        if let Some(counter) = &published {
            assert_eq!(counter.load(Ordering::Relaxed), 0);
        }
        drop(tight_decode);
        assert_eq!(wide_pool.granted(), 0);

        let tight_pool = QueryPool::new(steady - 1);
        let mut pool_build = Circuit::new(compiled(), None);
        pool_build.set_pool(Some(tight_pool.clone()), Some(tight_pool.work_parent()));
        pool_build.set_version_pool(published.clone()).unwrap();
        let mut pool_build_res = Ok(());
        let pool_build_largest = crate::test_alloc::record_largest(|| {
            pool_build_res = pool_build.build(snap.clone(), &Control::none());
        });
        assert!(matches!(
            pool_build_res,
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory
        ));
        assert_eq!(pool_build.version_publish_attempts, 1);
        assert_eq!(pool_build.version_allocs, 0);
        assert!(pool_build_largest < col_slots_bytes);
        if let Some(counter) = &published {
            assert_eq!(counter.load(Ordering::Relaxed), 0);
        }
        drop(pool_build);
        assert_eq!(tight_pool.granted(), 0);

        let tight_decode_pool = QueryPool::new(decode_ceiling - 1);
        let mut pool_decode = Circuit::new(compiled(), None);
        pool_decode.set_pool(
            Some(tight_decode_pool.clone()),
            Some(tight_decode_pool.work_parent()),
        );
        pool_decode.set_version_pool(published.clone()).unwrap();
        let mut pool_decode_res = Ok(());
        let pool_decode_largest = crate::test_alloc::record_largest(|| {
            pool_decode_res = pool_decode.decode(&body, &snap);
        });
        assert!(matches!(
            pool_decode_res,
            Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory
        ));
        assert_eq!(pool_decode.version_publish_attempts, 1);
        assert_eq!(pool_decode.version_allocs, 0);
        assert!(pool_decode_largest < col_slots_bytes);
        if let Some(counter) = &published {
            assert_eq!(counter.load(Ordering::Relaxed), 0);
        }
        drop(pool_decode);
        assert_eq!(tight_decode_pool.granted(), 0);
    }
}

/// An unrestricted view reads the shared delta in place: a pass whose footprint the
/// changes miss skips without copying the added or removed quads.
#[test]
fn an_unrestricted_disjoint_view_skips_without_copying_the_delta() {
    use crate::compile::compile;
    use sparkles_core::store::StoreOptions;
    let store = Store::in_memory(StoreOptions::default());
    let parsed = parse_query("SELECT ?s ?o WHERE { ?s <urn:p> ?o }", None, &[]).unwrap();
    let mut circuit = Circuit::new(compile(&parsed, None).unwrap(), None);
    circuit.build(store.snapshot(), &Control::none()).unwrap();
    let mut data = String::from("INSERT DATA { ");
    for i in 0..4096 {
        data.push_str(&format!("<urn:s{i}> <urn:other> <urn:o{i}> . "));
    }
    data.push('}');
    update::update(&store, &data, &QueryOptions::default()).unwrap();
    let delta = DeltaSet::read(&store, circuit.applied, &Control::none());
    assert!(delta.complete);
    assert_eq!(delta.added.len(), 4096);
    let whole = std::mem::size_of_val(delta.added.as_slice());
    let mut skipped = false;
    let largest = crate::test_alloc::record_largest(|| {
        skipped = matches!(
            circuit.advance(&delta, &Control::none()),
            Ok(Advance::Skipped)
        );
    });
    assert!(skipped, "a disjoint view skips the pass");
    assert!(
        largest < whole,
        "the pass allocated a {largest}-byte buffer for a {whole}-byte delta"
    );
}
