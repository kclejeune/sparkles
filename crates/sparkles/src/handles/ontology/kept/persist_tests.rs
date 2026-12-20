//! Persistence, restart, versioning, corruption, pinning, memory-budget, and concurrency
//! tests for kept OWL classifications (spec F24, roadmap item 1495).

use super::*;
use crate::handles::ontology::classify::ClassifyRequest;
use crate::handles::ontology::dl_query::{DlQueryRequest, DlReasoning};
use crate::handles::ontology::{ImportTargets, OntologyRequest};
use crate::{Dataset, DatasetOptions, Error};
use sparkles_core::check::{CheckOptions, Status as CheckStatus, check as check_store};
use sparkles_core::sparql::pool::QueryPool;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_owl::{Class, ClassExpression, read::Mode};
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const PREFIXES: &str = "
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX : <http://ex.org/>
";

fn sample_ontology_update() -> String {
    format!(
        "{PREFIXES}
         INSERT DATA {{
           :o a owl:Ontology .
           :Animal a owl:Class .
           :Mammal a owl:Class ; rdfs:subClassOf :Animal .
           :Dog a owl:Class ; rdfs:subClassOf :Mammal .
           :Canine a owl:Class ; owl:equivalentClass :Dog .
           :Plant a owl:Class .
           :Bad a owl:Class ; rdfs:subClassOf :Animal , :Plant .
           :Animal owl:disjointWith :Plant .
           :partOf a owl:ObjectProperty .
           :hasPart a owl:ObjectProperty ; owl:inverseOf :partOf .
           :Organ a owl:Class .
           :Heart a owl:Class ;
             rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :partOf ; owl:someValuesFrom :Organ ] .
           :Body a owl:Class ;
             owl:equivalentClass [ a owl:Restriction ; owl:onProperty :hasPart ; owl:someValuesFrom :Heart ] .
         }}"
    )
}

fn terminology_request() -> ClassifyRequest {
    ClassifyRequest {
        assertions: false,
        ..Default::default()
    }
}

#[test]
fn persisted_kept_classification_reloads_all_four_slots() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let slots = [(false, false), (false, true), (true, false), (true, true)];
    let expected = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{
                :A a owl:Class ; owl:disjointWith :B .
                :B a owl:Class .
                :x a :A , :B .
            }}"
        ))
        .unwrap();
        slots.map(|(assertions, el_only)| {
            let run = ds
                .ontology()
                .classify(
                    &req,
                    &ClassifyRequest {
                        assertions,
                        el_only,
                        ..Default::default()
                    },
                    &opts,
                )
                .unwrap();
            assert!(run.retained());
            assert_eq!(run.classification.consistent, !assertions);
            assert!(
                SlotKey::new(assertions, el_only)
                    .path_in(dir.path())
                    .is_file()
            );
            run.publication.id
        })
    };
    let ds = Dataset::open(dir.path()).unwrap();
    assert_eq!(
        expected
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4
    );
    for ((assertions, el_only), id) in slots.into_iter().zip(expected) {
        let h = ds.ontology();
        let kept = h
            .kept_classification(
                &req,
                &KeptQuery {
                    assertions,
                    el_only,
                    ..Default::default()
                },
                &opts,
            )
            .unwrap();
        assert_eq!(kept.status, Status::Available);
        assert_eq!(kept.result.unwrap().result_id, id);
        let run = h
            .classify(
                &req,
                &ClassifyRequest {
                    assertions,
                    el_only,
                    ..Default::default()
                },
                &opts,
            )
            .unwrap();
        assert!(run.reused);
        assert_eq!(run.publication.id, id);
        assert_eq!(run.classification.consistent, !assertions);
    }
}

#[test]
fn reload_respects_retention_reserved_by_another_slot_flight() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let assertions = KeptQuery {
        assertions: true,
        ..Default::default()
    };
    {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        for request in [terminology_request(), ClassifyRequest::default()] {
            assert!(
                ds.ontology()
                    .classify(&req, &request, &opts)
                    .unwrap()
                    .retained()
            );
        }
    }

    let ds = Dataset::open(dir.path()).unwrap();
    let h = ds.ontology();
    for query in [&KeptQuery::default(), &assertions] {
        assert_eq!(
            h.kept_classification(&req, query, &opts).unwrap().status,
            Status::Available
        );
    }
    let state = ds.state();
    let (prior_id, cap) = {
        let mut cache = state.classify_cache.lock();
        let tbox = cache.slot(false, false);
        let prior_id = tbox.publication.as_ref().unwrap().id;
        let active_bytes = tbox.entry.as_ref().unwrap().retained_bytes;
        let abox = cache.slot_mut(true, false);
        let reload_bytes = abox.entry.as_ref().unwrap().retained_bytes;
        *abox = KeptSlot::default();
        assert!(active_bytes > 0 && reload_bytes > 0);
        (prior_id, active_bytes.max(reload_bytes))
    };
    struct RestoreCap(usize);
    impl Drop for RestoreCap {
        fn drop(&mut self) {
            TEST_RETENTION_CAP.with(|c| c.set(self.0));
        }
    }
    let _restore = RestoreCap(TEST_RETENTION_CAP.with(|c| c.replace(cap)));

    let snapshot = ds.store().snapshot();
    let flight = KeptFlight::begin(
        state,
        state.classify_flight.lock(),
        InputKey::of(&h, &req, &snapshot),
        false,
        false,
        snapshot.commit,
        "classify",
    );
    let result = h.kept_classification(&req, &assertions, &opts);
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));
    flight.finish_err(true);
    {
        let cache = state.classify_cache.lock();
        assert_eq!(
            cache.slot(false, false).publication.as_ref().unwrap().id,
            prior_id
        );
        assert!(cache.slot(true, false).publication.is_none());
    }
    assert_eq!(
        h.kept_classification(&req, &assertions, &opts)
            .unwrap()
            .status,
        Status::Available
    );
    assert!(
        state
            .classify_cache
            .lock()
            .slot(false, false)
            .publication
            .is_none()
    );

    let terminology = KeptQuery::default();
    assert_eq!(
        h.kept_classification(&req, &terminology, &opts)
            .unwrap()
            .result
            .unwrap()
            .result_id,
        prior_id
    );
    let replacement = OntologyRequest {
        imports: ImportMode::None,
        ..req.clone()
    };
    let mut flight = KeptFlight::begin(
        state,
        state.classify_flight.lock(),
        InputKey::of(&h, &replacement, &snapshot),
        false,
        false,
        snapshot.commit,
        "classify",
    );
    let result = h.kept_classification(&req, &assertions, &opts);
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));

    flight.begin_mutation();
    assert_eq!(
        h.kept_classification(&req, &assertions, &opts)
            .unwrap()
            .status,
        Status::Available
    );
    assert_eq!(
        h.kept_classification(&replacement, &terminology, &opts)
            .unwrap()
            .status,
        Status::Running
    );
    flight.finish_err(false);
}

#[test]
fn persisted_kept_classification_survives_dataset_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();

    let (
        meta_default,
        outcome_default,
        roots_default,
        parents_default,
        children_default,
        equivs_default,
        sources_default,
        excluded_default,
        entity_default,
        axioms_default,
        dl_default,
        meta_el,
        excluded_el,
    ) = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();

        let h = ds.ontology();
        let c_default = h
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        assert!(c_default.retained());
        assert!(!c_default.reused);

        let c_el = h
            .classify(
                &req,
                &ClassifyRequest {
                    assertions: false,
                    el_only: true,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap();
        assert!(c_el.retained());
        assert!(!c_el.reused);

        // Both slot files exist on disk without leftover temporary files.
        let p_default = persist::SlotKey::terminology(false).path_in(dir.path());
        let p_el = persist::SlotKey::terminology(true).path_in(dir.path());
        assert!(p_default.is_file(), "default persisted slot missing");
        assert!(p_el.is_file(), "el-only persisted slot missing");
        let entries: Vec<_> = std::fs::read_dir(dir.path().join(persist::DIR))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(entries.len(), 2, "no leftover temp files");

        let st = h
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(st.status, Status::Available);
        let meta_default = st.result.clone().unwrap();
        let outcome_default = st.outcome.clone().unwrap();

        let roots_default = h
            .kept_classification(
                &req,
                &KeptQuery {
                    part: Part::Roots,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap()
            .page
            .unwrap();
        let parents_default = h
            .kept_classification(
                &req,
                &KeptQuery {
                    part: Part::Parents,
                    about: Some("http://ex.org/Dog".into()),
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap()
            .page
            .unwrap();
        let children_default = h
            .kept_classification(
                &req,
                &KeptQuery {
                    part: Part::Children,
                    about: Some("http://ex.org/Mammal".into()),
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap()
            .page
            .unwrap();
        let equivs_default = h
            .kept_classification(
                &req,
                &KeptQuery {
                    part: Part::Equivalents,
                    about: Some("http://ex.org/Dog".into()),
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap()
            .page
            .unwrap();
        let sources_default = h
            .kept_classification(
                &req,
                &KeptQuery {
                    part: Part::Sources,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap()
            .page
            .unwrap();
        let excluded_default = h
            .kept_classification(
                &req,
                &KeptQuery {
                    part: Part::Excluded,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap()
            .page
            .unwrap();
        let entity_default = h
            .kept_entity(
                &req,
                &KeptEntityQuery::new("http://ex.org/Dog"),
                &QueryOptions::default(),
            )
            .unwrap();
        let axioms_default = h
            .kept_axioms(&req, &KeptAxiomQuery::default(), &QueryOptions::default())
            .unwrap();

        let mut dlq = DlQueryRequest::new(ClassExpression::Class(Class::new("http://ex.org/Dog")));
        dlq.reasoning = DlReasoning::El;
        dlq.answers.instances = false;
        let dl_default = h.dl_query(&req, &dlq, &QueryOptions::default()).unwrap();

        let st_el = h
            .kept_classification(
                &req,
                &KeptQuery {
                    el_only: true,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap();
        assert_eq!(st_el.status, Status::Available);
        let excluded_el = h
            .kept_classification(
                &req,
                &KeptQuery {
                    part: Part::Excluded,
                    el_only: true,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap()
            .page
            .unwrap();
        assert!(
            excluded_el.total > 0,
            "el-only excludes inverse object property"
        );

        (
            meta_default,
            outcome_default,
            roots_default,
            parents_default,
            children_default,
            equivs_default,
            sources_default,
            excluded_default,
            entity_default,
            axioms_default,
            dl_default,
            st_el.result.unwrap(),
            excluded_el,
        )
    };

    // Reopen from disk (simulated restart).
    let ds2 = Dataset::open(dir.path()).unwrap();
    let h2 = ds2.ontology();

    // Kept status and every paged view reload cleanly with identical resultId & fingerprints.
    let st2 = h2
        .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
        .unwrap();
    assert_eq!(st2.status, Status::Available);
    let meta2 = st2.result.unwrap();
    assert_eq!(meta2.result_id, meta_default.result_id);
    assert_eq!(meta2.classified_commit, meta_default.classified_commit);
    assert_eq!(meta2.input_fingerprint, meta_default.input_fingerprint);
    assert_eq!(meta2.source_fingerprint, meta_default.source_fingerprint);
    assert_eq!(meta2.content_fingerprint, meta_default.content_fingerprint);
    assert_eq!(
        serde_json::to_value(st2.outcome.unwrap()).unwrap(),
        serde_json::to_value(outcome_default).unwrap()
    );

    // Pinned continuation with persisted resultId works across the restart!
    let pinned_q = KeptQuery {
        part: Part::Parents,
        about: Some("http://ex.org/Dog".into()),
        result_id: Some(meta_default.result_id),
        ..Default::default()
    };
    let parents2 = h2
        .kept_classification(&req, &pinned_q, &QueryOptions::default())
        .unwrap()
        .page
        .unwrap();
    assert_eq!(
        serde_json::to_value(&parents2).unwrap(),
        serde_json::to_value(&parents_default).unwrap()
    );

    for (part, about, expected) in [
        (Part::Roots, None, &roots_default),
        (
            Part::Children,
            Some("http://ex.org/Mammal".to_string()),
            &children_default,
        ),
        (
            Part::Equivalents,
            Some("http://ex.org/Dog".to_string()),
            &equivs_default,
        ),
        (Part::Sources, None, &sources_default),
        (Part::Excluded, None, &excluded_default),
    ] {
        let got = h2
            .kept_classification(
                &req,
                &KeptQuery {
                    part,
                    about,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap()
            .page
            .unwrap();
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            serde_json::to_value(expected).unwrap(),
            "part {part:?} must match after restart"
        );
    }

    // kept_entity and kept_axioms match after restart.
    let entity2 = h2
        .kept_entity(
            &req,
            &KeptEntityQuery::new("http://ex.org/Dog"),
            &QueryOptions::default(),
        )
        .unwrap();
    assert_eq!(entity2.read.status, Status::Available);
    assert_eq!(
        serde_json::to_value(&entity2.parents).unwrap(),
        serde_json::to_value(&entity_default.parents).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&entity2.equivalents).unwrap(),
        serde_json::to_value(&entity_default.equivalents).unwrap()
    );

    let axioms2 = h2
        .kept_axioms(&req, &KeptAxiomQuery::default(), &QueryOptions::default())
        .unwrap();
    assert_eq!(axioms2.read.status, Status::Available);
    assert_eq!(axioms2.total, axioms_default.total);
    assert_eq!(axioms2.axioms, axioms_default.axioms);

    // Named-class DL query answers directly from reloaded kept taxonomy without saturating.
    let mut dlq = DlQueryRequest::new(ClassExpression::Class(Class::new("http://ex.org/Dog")));
    dlq.reasoning = DlReasoning::El;
    dlq.answers.instances = false;
    let dl2 = h2.dl_query(&req, &dlq, &QueryOptions::default()).unwrap();
    assert!(dl2.incremental);
    assert_eq!(dl2.satisfiable, dl_default.satisfiable);
    assert_eq!(dl2.consistent, dl_default.consistent);
    assert_eq!(dl2.equivalents, dl_default.equivalents);
    assert_eq!(dl2.direct_superclasses, dl_default.direct_superclasses);
    assert_eq!(dl2.superclasses, dl_default.superclasses);
    assert_eq!(dl2.direct_subclasses, dl_default.direct_subclasses);
    assert_eq!(dl2.subclasses, dl_default.subclasses);

    // EL-only slot reloads independently with identical excluded axioms.
    let st_el2 = h2
        .kept_classification(
            &req,
            &KeptQuery {
                part: Part::Excluded,
                el_only: true,
                ..Default::default()
            },
            &QueryOptions::default(),
        )
        .unwrap();
    assert_eq!(st_el2.status, Status::Available);
    assert_eq!(st_el2.result.unwrap().result_id, meta_el.result_id);
    assert_eq!(
        serde_json::to_value(st_el2.page.unwrap()).unwrap(),
        serde_json::to_value(&excluded_el).unwrap()
    );

    let reused = h2
        .classify(&req, &terminology_request(), &QueryOptions::default())
        .unwrap();
    assert!(reused.reused);
    assert_eq!(reused.publication.id, meta_default.result_id);
}

#[test]
fn in_memory_dataset_never_writes_persisted_files() {
    let ds = Dataset::memory();
    ds.update(&sample_ontology_update()).unwrap();
    assert!(ds.store().root().is_none());
    let c = ds
        .ontology()
        .classify(
            &OntologyRequest::default(),
            &terminology_request(),
            &QueryOptions::default(),
        )
        .unwrap();
    assert!(c.retained());
    let kept = ds
        .ontology()
        .kept_classification(
            &OntologyRequest::default(),
            &KeptQuery::default(),
            &QueryOptions::default(),
        )
        .unwrap();
    assert_eq!(kept.status, Status::Available);
}

#[test]
fn unknown_newer_format_version_is_refused_without_modifying_file() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let p_default = persist::SlotKey::terminology(false).path_in(dir.path());
    let pub_for_write;
    {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        let c = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        pub_for_write = c.publication.clone();
    }

    // Rewrite version bytes [8..12] to unknown future version 99.
    let mut raw = std::fs::read(&p_default).unwrap();
    assert_eq!(&raw[0..8], &persist::MAGIC);
    raw[8..12].copy_from_slice(&99u32.to_le_bytes());
    std::fs::write(&p_default, &raw).unwrap();

    // Store::open and Dataset::open must still succeed.
    let ds2 = Dataset::open(dir.path()).unwrap();
    let h2 = ds2.ontology();

    // Reading kept classification, entity, axioms, or classifying refuses cleanly with Unsupported.
    let err = h2
        .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
        .unwrap_err();
    assert!(
        matches!(err, Error::Unsupported(ref msg) if msg.contains("version 99") && msg.contains("newer release")),
        "expected Unsupported newer-release error, got: {err:?}"
    );

    let err_entity = h2
        .kept_entity(
            &req,
            &KeptEntityQuery::new("http://ex.org/Dog"),
            &QueryOptions::default(),
        )
        .unwrap_err();
    assert!(
        matches!(err_entity, Error::Unsupported(_)),
        "{err_entity:?}"
    );

    let err_axioms = h2
        .kept_axioms(&req, &KeptAxiomQuery::default(), &QueryOptions::default())
        .unwrap_err();
    assert!(
        matches!(err_axioms, Error::Unsupported(_)),
        "{err_axioms:?}"
    );

    let err_classify = match h2.classify(&req, &terminology_request(), &QueryOptions::default()) {
        Ok(_) => panic!("expected Unsupported from classify on unknown version"),
        Err(e) => e,
    };
    assert!(
        matches!(err_classify, Error::Unsupported(_)),
        "{err_classify:?}"
    );

    // Direct write_slot also refuses to overwrite an unknown-version file.
    let err_write = persist::write_slot(
        ds2.store(),
        persist::SlotKey::terminology(false),
        &pub_for_write,
        &QueryOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(err_write, Error::Unsupported(_)), "{err_write:?}");

    // On-disk file must remain byte-for-byte untouched!
    assert_eq!(std::fs::read(&p_default).unwrap(), raw);
}

#[test]
fn corrupt_and_truncated_persisted_files_fail_safely_and_recover() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let p_default = persist::SlotKey::terminology(false).path_in(dir.path());
    {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        ds.ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
    }
    let valid = std::fs::read(&p_default).unwrap();

    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    let trunc_short = valid[..6].to_vec();
    let trunc_hdr = valid[..30].to_vec();
    let trunc_body = valid[..valid.len() - 5].to_vec();
    let mut trailing = valid.clone();
    trailing.push(0x42);
    let mut flipped = valid.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 0x01;

    for (label, bytes) in [
        ("bad_magic", bad_magic),
        ("trunc_short", trunc_short),
        ("trunc_hdr", trunc_hdr),
        ("trunc_body", trunc_body),
        ("trailing", trailing),
        ("flipped_bit", flipped),
    ] {
        std::fs::write(&p_default, &bytes).unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        let snap = ds.store().snapshot();
        let expected = InputKey::of(&ds.ontology(), &req, &snap);
        let direct = persist::read_slot(persist::ReadSlotRequest {
            root: dir.path(),
            slot: persist::SlotKey::terminology(false),
            bound_store_id: ds.store().branch_id(),
            snap: &snap,
            head_commit: snap.commit,
            expected_input: &expected,
            opts: &QueryOptions::default(),
            pool: None,
        });
        assert!(
            matches!(direct, Err(Error::Corrupt(_))),
            "{label}: expected Corrupt, got {:?}",
            direct.err()
        );
        // Higher-level kept read degrades cleanly to Unavailable without panicking or mutating file.
        let kept = ds
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(kept.status, Status::Unavailable, "{label}");
        assert_eq!(kept.reason, Some("notKept"), "{label}");
        assert_eq!(
            std::fs::read(&p_default).unwrap(),
            bytes,
            "{label}: read must not modify disk file"
        );
    }

    // Reclassifying replaces the corrupt file atomically and survives the next reopen.
    {
        let ds = Dataset::open(dir.path()).unwrap();
        let c = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        assert!(!c.reused);
        assert!(c.retained());
    }
    let ds = Dataset::open(dir.path()).unwrap();
    let kept = ds
        .ontology()
        .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
        .unwrap();
    assert_eq!(kept.status, Status::Available);
}

#[test]
fn stale_commit_wrong_generation_wrong_branch_and_different_scope() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();

    // 1. Stale commit across restart: commit 1 classified, commit 2 added before restart.
    let (commit1, id1) = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        let c = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        let c1 = c.opened.snapshot.commit;
        let id1 = c.publication.id;
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{ :Cat a owl:Class ; rdfs:subClassOf :Mammal . }}"
        ))
        .unwrap();
        (c1, id1)
    };
    {
        let ds = Dataset::open(dir.path()).unwrap();
        let h = ds.ontology();
        // At head (commit 2), reports Mismatch with staleCommit == commit1!
        let at_head = h
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(at_head.status, Status::Mismatch);
        assert_eq!(at_head.reason, Some("commitMismatch"));
        assert_eq!(at_head.stale_commit, Some(commit1));

        // At historical commit 1, reports Available with exact resultId!
        let mut req_c1 = req.clone();
        req_c1.at = Some(crate::history::At::Commit(commit1));
        let at_c1 = h
            .kept_classification(&req_c1, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(at_c1.status, Status::Available);
        assert_eq!(at_c1.result.unwrap().result_id, id1);

        // Classifying at head reclassifies and updates the persisted file to commit 2.
        let c2 = h
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        assert!(!c2.reused);
        assert!(c2.retained());
    }

    // 2. Generation change (compaction) invalidates the old-generation persisted file on restart.
    {
        let ds = Dataset::open(dir.path()).unwrap();
        let gen_before = ds.store().snapshot().generation.name.clone();
        ds.store().compact().unwrap();
        let gen_after = ds.store().snapshot().generation.name.clone();
        assert_ne!(gen_before, gen_after);
    }
    {
        let ds = Dataset::open(dir.path()).unwrap();
        let kept = ds
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(kept.status, Status::Unavailable);
        assert_eq!(kept.reason, Some("notKept"));
    }

    // 3. File copied from another dataset or branch is never served.
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    {
        let ds_a = Dataset::open(dir_a.path()).unwrap();
        ds_a.update(&sample_ontology_update()).unwrap();
        ds_a.ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
    }
    {
        let ds_b = Dataset::open(dir_b.path()).unwrap();
        ds_b.update(&sample_ontology_update()).unwrap();
    }
    let src_file = persist::SlotKey::terminology(false).path_in(dir_a.path());
    let dst_file = persist::SlotKey::terminology(false).path_in(dir_b.path());
    std::fs::create_dir_all(dst_file.parent().unwrap()).unwrap();
    std::fs::copy(&src_file, &dst_file).unwrap();
    {
        let ds_b = Dataset::open(dir_b.path()).unwrap();
        let kept = ds_b
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(kept.status, Status::Unavailable);
    }

    // 4. Branch isolation: main's persisted file is never served on a branch, and branch
    // deletion cleans up its persisted file.
    {
        let ds_a = Dataset::open(dir_a.path()).unwrap();
        ds_a.create_branch("exp", &crate::branch::BranchOptions::default())
            .unwrap();
        let br = ds_a.branch("exp").unwrap();
        let br_root = br.store().root().unwrap().to_path_buf();
        // Copy main's persisted file into branch directory: bound_store_id differs, must reject!
        let br_file = persist::SlotKey::terminology(false).path_in(&br_root);
        std::fs::create_dir_all(br_file.parent().unwrap()).unwrap();
        std::fs::copy(&src_file, &br_file).unwrap();
        let kept_br = br
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(kept_br.status, Status::Unavailable);
        // Classify on the branch -> persists under branch directory, survives reopen!
        let c_br = br
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        assert!(c_br.retained());
        drop(br);
        ds_a.delete_branch("exp", true).unwrap();
        assert!(
            !br_root.exists(),
            "branch deletion cleans up persisted files"
        );
    }

    // 5. Different graph scope / mode / imports / import_targets never match persisted scope.
    let dir_scope = tempfile::tempdir().unwrap();
    let g_req = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:ont".into())],
        imports: ImportMode::Dataset,
        mode: Mode::Lenient,
        ..Default::default()
    };
    {
        let ds = Dataset::open(dir_scope.path()).unwrap();
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{ GRAPH <urn:ont> {{ :A a owl:Class . :B a owl:Class ; rdfs:subClassOf :A . }} }}"
        ))
        .unwrap();
        ds.ontology()
            .classify(&g_req, &terminology_request(), &QueryOptions::default())
            .unwrap();
    }
    {
        let ds = Dataset::open(dir_scope.path()).unwrap();
        let h = ds.ontology();
        // Default graph != <urn:ont>
        assert_eq!(
            h.kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
                .unwrap()
                .status,
            Status::Unavailable
        );
        // Different mode (Strict != Lenient)
        let mut strict_req = g_req.clone();
        strict_req.mode = Mode::Strict;
        assert_eq!(
            h.kept_classification(&strict_req, &KeptQuery::default(), &QueryOptions::default())
                .unwrap()
                .status,
            Status::Unavailable
        );
        // Different imports mode (None != Dataset)
        let mut no_imp = g_req.clone();
        no_imp.imports = ImportMode::None;
        assert_eq!(
            h.kept_classification(&no_imp, &KeptQuery::default(), &QueryOptions::default())
                .unwrap()
                .status,
            Status::Unavailable
        );
        // Different import_targets digest
        let mut diff_targets = g_req.clone();
        let mut map = std::collections::BTreeMap::new();
        map.insert("http://ex.org/imp".to_string(), "urn:other".to_string());
        diff_targets.import_targets = ImportTargets {
            map,
            ..Default::default()
        };
        assert_eq!(
            h.kept_classification(
                &diff_targets,
                &KeptQuery::default(),
                &QueryOptions::default()
            )
            .unwrap()
            .status,
            Status::Unavailable
        );
        // Exact matching request succeeds!
        assert_eq!(
            h.kept_classification(&g_req, &KeptQuery::default(), &QueryOptions::default())
                .unwrap()
                .status,
            Status::Available
        );
    }
}

#[test]
fn reload_honors_memory_budget_pool_admission_and_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        ds.ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
    }

    // 1. Tight max_memory_bytes refuses reload without poisoning subsequent reads.
    {
        let ds = Dataset::open(dir.path()).unwrap();
        let tight = QueryOptions {
            max_memory_bytes: Some(128),
            ..Default::default()
        };
        let err = ds
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &tight)
            .unwrap_err();
        assert!(matches!(err, Error::BudgetExceeded(_)), "{err:?}");

        let ok = ds
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(ok.status, Status::Available);
    }

    // 2. Cancelled caller stops cleanly without poisoning subsequent reads.
    {
        let ds = Dataset::open(dir.path()).unwrap();
        let cancelled = QueryOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        };
        let err = ds
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &cancelled)
            .unwrap_err();
        assert!(matches!(err, Error::Cancelled), "{err:?}");

        let ok = ds
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(ok.status, Status::Available);
    }

    // 3. QueryPool retained admission charges cleanly and releases to 0 on drop.
    {
        let pool = QueryPool::with_retained_capacity(64 << 20, 64 << 20).unwrap();
        {
            let ds = Dataset::open_with(
                dir.path(),
                DatasetOptions {
                    pool: Some(pool.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            let ok = ds
                .ontology()
                .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
                .unwrap();
            assert_eq!(ok.status, Status::Available);
            assert!(
                pool.domain_stats().retained_reserved > 0,
                "reloaded kept classification must charge retained pool"
            );
        }
        assert_eq!(
            pool.domain_stats().retained_reserved,
            0,
            "dropping dataset must release all retained pool credit"
        );
    }

    // 4. Tiny QueryPool refuses reload cleanly with BudgetExceeded.
    {
        let tiny_pool = QueryPool::with_retained_capacity(128, 128).unwrap();
        let ds = Dataset::open_with(
            dir.path(),
            DatasetOptions {
                pool: Some(tiny_pool.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let err = ds
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap_err();
        assert!(matches!(err, Error::BudgetExceeded(_)), "{err:?}");
        assert_eq!(tiny_pool.domain_stats().retained_reserved, 0);
    }
}

#[test]
fn concurrent_reloads_and_store_check_hygiene() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let expected_id = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        let c = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        c.publication.id
    };

    // sparkles check and Store::open stay clean with persisted kept files present.
    let report = check_store(dir.path(), &CheckOptions { quick: false }).unwrap();
    assert_ne!(report.status, CheckStatus::Error, "{}", report.to_text());
    drop(Store::open(dir.path(), StoreOptions::default()).unwrap());

    // 8 concurrent threads reload simultaneously under a shared QueryPool.
    let pool = QueryPool::with_retained_capacity(64 << 20, 64 << 20).unwrap();
    {
        let ds = Arc::new(
            Dataset::open_with(
                dir.path(),
                DatasetOptions {
                    pool: Some(pool.clone()),
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let results: Vec<_> = std::thread::scope(|s| {
            (0..8)
                .map(|_| {
                    let ds = ds.clone();
                    let req = req.clone();
                    let barrier = barrier.clone();
                    s.spawn(move || {
                        barrier.wait();
                        ds.ontology()
                            .kept_classification(
                                &req,
                                &KeptQuery::default(),
                                &QueryOptions::default(),
                            )
                            .unwrap()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect()
        });
        for r in results {
            assert_eq!(r.status, Status::Available);
            assert_eq!(r.result.unwrap().result_id, expected_id);
        }
        let retained = pool.domain_stats().retained_reserved;
        assert!(retained > 0);
        // Retained bytes reflect a single publication (quantized to 128 KiB leases), not 8x.
        let slot_bytes = ds
            .state()
            .classify_cache
            .lock()
            .slot(false, false)
            .entry
            .as_ref()
            .unwrap()
            .retained_bytes as u64;
        assert!(
            retained >= slot_bytes && retained < slot_bytes + 256 * 1024,
            "retained={retained}, slot_bytes={slot_bytes}"
        );
    }
    assert_eq!(pool.domain_stats().retained_reserved, 0);
}

// ------------------------------------------------------------ Round 1 regression tests ----

fn large_class_hierarchy_update(graph: Option<&str>, count: usize) -> String {
    let mut body = String::new();
    body.push_str(PREFIXES);
    body.push_str("INSERT DATA { ");
    if let Some(g) = graph {
        body.push_str(&format!("GRAPH <{g}> {{ "));
    }
    body.push_str(":o a owl:Ontology . :Root a owl:Class . ");
    for i in 0..count {
        body.push_str(&format!(
            ":Cls{i:04} a owl:Class ; rdfs:subClassOf :Root . "
        ));
    }
    if graph.is_some() {
        body.push_str("} ");
    }
    body.push('}');
    body
}

fn wrap_spkclsf_v1(body: &[u8]) -> Vec<u8> {
    wrap_spkclsf(1, body)
}

fn wrap_spkclsf(version: u32, body: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let digest: [u8; 32] = Sha256::digest(body).into();
    let mut out = Vec::with_capacity(52 + body.len());
    out.extend_from_slice(&persist::MAGIC);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(&digest);
    out.extend_from_slice(body);
    out
}

fn push_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

fn push_str(buf: &mut Vec<u8>, s: &str) {
    push_varint(buf, s.len() as u64);
    buf.extend_from_slice(s.as_bytes());
}

/// Build a syntactically valid `SPKCLSF` v1 body matching `ds`'s current snapshot for
/// crafting checksum-valid semantic corruption and excluded-axiom test fixtures.
fn craft_v1_body(
    ds: &Dataset,
    snap: &crate::store::Snapshot,
    excluded_raw: &[(&str, u8, &str, &str)],
    nodes: &[(&[&str], &[usize], &[usize])],
    at: &[(u32, u32)],
) -> Vec<u8> {
    let mut b = Vec::new();
    // Section 1: Pinning & Provenance
    b.extend_from_slice(Uuid::new_v4().as_bytes()); // result_id
    b.extend_from_slice(snap.dataset_id.as_bytes()); // family_id
    b.extend_from_slice(ds.store().branch_id().as_bytes()); // bound_store_id
    b.extend_from_slice(&snap.commit.to_le_bytes()); // commit
    push_str(&mut b, &snap.generation.name); // generation
    b.extend_from_slice(&snap.len().to_le_bytes()); // quad_count
    b.extend_from_slice(&snap.dvocab_len.to_le_bytes()); // dvocab_len
    // flags: consistent=1, complete=1, complete_for_taken=1
    b.push((1 << 4) | (1 << 5) | (1 << 6));
    b.push(1); // imports: dataset
    b.push(0); // mode: lenient
    b.push(0); // expansion: cautious
    b.push(0); // consistency: Consistent
    b.push(0); // tier: El
    let expected = InputKey::of(&ds.ontology(), &OntologyRequest::default(), snap);
    b.extend_from_slice(&expected.import_targets.to_le_bytes()); // import_targets
    push_varint(&mut b, 1); // graphs.len()
    push_str(&mut b, "default");
    push_varint(&mut b, 1); // resolved.len()
    push_str(&mut b, "default");
    push_varint(&mut b, 1); // requested
    push_varint(&mut b, 0); // imports.len()
    push_varint(&mut b, 0); // warnings.len()
    push_str(&mut b, "sha256:in");
    push_str(&mut b, "sha256:src");
    push_str(&mut b, "sha256:content");

    // Section 2: Stats
    b.extend_from_slice(&0u16.to_le_bytes());
    for _ in 0..15 {
        push_varint(&mut b, 0);
    }

    // Section 3: Unmapped, incomplete, excluded
    push_varint(&mut b, 0); // unmapped count
    push_varint(&mut b, 0); // unmapped triples len
    push_varint(&mut b, 0); // incomplete len
    push_varint(&mut b, excluded_raw.len() as u64);
    for &(json, tag, a, c) in excluded_raw {
        push_str(&mut b, json);
        b.push(tag);
        if tag == 0 {
            push_str(&mut b, a);
            push_str(&mut b, c);
        } else {
            push_str(&mut b, a);
        }
    }

    // Section 4: Taxonomy
    push_varint(&mut b, nodes.len() as u64);
    for &(classes, parents, children) in nodes {
        push_varint(&mut b, classes.len() as u64);
        for &c in classes {
            push_str(&mut b, c);
        }
        push_varint(&mut b, parents.len() as u64);
        for &p in parents {
            push_varint(&mut b, p as u64);
        }
        push_varint(&mut b, children.len() as u64);
        for &ch in children {
            push_varint(&mut b, ch as u64);
        }
    }
    push_varint(&mut b, at.len() as u64);
    for &(n, k) in at {
        b.extend_from_slice(&n.to_le_bytes());
        b.extend_from_slice(&k.to_le_bytes());
    }
    b
}

#[test]
fn r1_p1_1_reload_waiter_reenters_only_after_reload_lock_drops() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&large_class_hierarchy_update(None, 80)).unwrap();
        ds.ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
    }

    let pool = QueryPool::new(8 << 20);
    let ds = Dataset::open_with(
        dir.path(),
        DatasetOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let observed = Arc::new(AtomicUsize::new(0));
    let ticket = pool.enter(
        pool.capacity(),
        Some(Arc::new({
            let (ds, req, observed) = (ds.clone(), req.clone(), observed.clone());
            move || {
                let unlocked = ds.state().classify_reload[0].try_lock().is_some();
                if observed
                    .compare_exchange(
                        0,
                        if unlocked { 1 } else { 2 },
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    )
                    .is_ok()
                    && unlocked
                    && ds
                        .ontology()
                        .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
                        .is_ok_and(|r| r.status == Status::Available)
                {
                    observed.store(3, Ordering::SeqCst);
                }
            }
        })),
    );
    // Allow initial credit reservation on `pool` (via `work_parent`), then trip `max_memory_bytes`
    // mid-decode so dropping credit wakes the pool waiter on the failure path.
    let err = ds
        .ontology()
        .kept_classification(
            &req,
            &KeptQuery::default(),
            &QueryOptions {
                pool: Some(pool.clone()),
                max_memory_bytes: Some(2048),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(matches!(err, Error::BudgetExceeded(_)), "{err:?}");
    assert_eq!(
        observed.load(Ordering::SeqCst),
        3,
        "queued pool waiter must run only after classify_reload[slot] has been released"
    );
    drop(ticket);
}

#[test]
fn r1_p1_2_older_commit_and_delayed_request_never_replace_newer_persisted_publication() {
    use crate::history::At;

    // 1. Explicit `OntologyRequest.at = Some(At::Commit(old))` on an unpinned handle.
    let dir1 = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let (commit1, commit2, id2) = {
        let ds = Dataset::open(dir1.path()).unwrap();
        ds.update(&format!("{PREFIXES} INSERT DATA {{ :A a owl:Class . }}"))
            .unwrap();
        let c1 = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        let commit1 = c1.publication.source.commit;

        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{ :B a owl:Class ; rdfs:subClassOf :A . }}"
        ))
        .unwrap();
        let c2 = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        let commit2 = c2.publication.source.commit;
        let id2 = c2.publication.id;
        assert!(commit2 > commit1);

        let old_req = OntologyRequest {
            at: Some(At::Commit(commit1)),
            ..Default::default()
        };
        let old_run = ds
            .ontology()
            .classify(
                &old_req,
                &ClassifyRequest {
                    assertions: false,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap();
        assert!(
            !old_run.retained(),
            "historical commit must not replace head"
        );
        assert_eq!(old_run.publication.source.commit, commit1);

        let live = ds
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(live.status, Status::Available);
        assert_eq!(live.result.unwrap().result_id, id2);
        (commit1, commit2, id2)
    };
    {
        let ds2 = Dataset::open(dir1.path()).unwrap();
        let live = ds2
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(
            live.status,
            Status::Available,
            "persisted head commit {commit2} must survive older-commit classify at {commit1}"
        );
        let meta = live.result.unwrap();
        assert_eq!(meta.classified_commit, commit2);
        assert_eq!(meta.result_id, id2);
    }

    // 2. Delayed ordinary request whose captured head is superseded before taking the flight.
    let dir2 = tempfile::tempdir().unwrap();
    let (commit_old, commit_new, id_new) = {
        let ds = Dataset::open(dir2.path()).unwrap();
        ds.update(&format!("{PREFIXES} INSERT DATA {{ :A a owl:Class . }}"))
            .unwrap();
        let commit_old = ds.store().snapshot().commit;
        let newer_cell = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (ds_hook, cell_hook) = (ds.clone(), newer_cell.clone());
        super::super::classify::BEFORE_FLIGHT.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                ds_hook
                    .update(&format!(
                        "{PREFIXES} INSERT DATA {{ :B a owl:Class ; rdfs:subClassOf :A . }}"
                    ))
                    .unwrap();
                let c = ds_hook
                    .ontology()
                    .classify(
                        &OntologyRequest::default(),
                        &terminology_request(),
                        &QueryOptions::default(),
                    )
                    .unwrap();
                *cell_hook.borrow_mut() = Some((c.publication.source.commit, c.publication.id));
            }));
        });
        let delayed = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        let (commit_new, id_new) = newer_cell
            .borrow()
            .expect("hook committed and classified newer head");
        assert!(commit_new > commit_old);
        assert_eq!(delayed.publication.source.commit, commit_old);
        assert!(
            !delayed.retained(),
            "superseded request must not replace head"
        );
        (commit_old, commit_new, id_new)
    };
    {
        let ds2 = Dataset::open(dir2.path()).unwrap();
        let live = ds2
            .ontology()
            .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
            .unwrap();
        assert_eq!(
            live.status,
            Status::Available,
            "persisted head {commit_new} must survive delayed request at {commit_old}"
        );
        let meta = live.result.unwrap();
        assert_eq!(meta.classified_commit, commit_new);
        assert_eq!(meta.result_id, id_new);
    }
}

#[test]
fn r1_p1_3_writer_preserves_unreadable_and_readable_future_version_files_through_classify() {
    let req = OntologyRequest::default();
    let mut raw_v99 = Vec::new();
    raw_v99.extend_from_slice(&persist::MAGIC);
    raw_v99.extend_from_slice(&99u32.to_le_bytes());
    raw_v99.extend_from_slice(b"future-format-opaque-payload-1234567890");

    // 1. Readable future-version file when a live publication already suppresses reload.
    {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&format!("{PREFIXES} INSERT DATA {{ :A a owl:Class . }}"))
            .unwrap();
        ds.ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        let slot_path = persist::SlotKey::terminology(false).path_in(dir.path());
        std::fs::write(&slot_path, &raw_v99).unwrap();

        // Advance commit and classify while the live publication suppresses reload.
        ds.update(&format!("{PREFIXES} INSERT DATA {{ :B a owl:Class . }}"))
            .unwrap();
        let err =
            match ds
                .ontology()
                .classify(&req, &terminology_request(), &QueryOptions::default())
            {
                Err(e) => e,
                Ok(_) => {
                    panic!("write-time future format refusal must propagate Error::Unsupported")
                }
            };
        assert!(
            matches!(err, Error::Unsupported(_)),
            "write-time future format refusal must propagate Error::Unsupported, got {err:?}"
        );
        assert_eq!(
            std::fs::read(&slot_path).unwrap(),
            raw_v99,
            "existing future-version file must remain byte-for-byte intact"
        );
    }

    // 2. Unreadable (mode 000) future-version file on Unix must fail closed and stay intact.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let slot_path = persist::SlotKey::terminology(false).path_in(dir.path());
        {
            let ds = Dataset::open(dir.path()).unwrap();
            ds.update(&format!("{PREFIXES} INSERT DATA {{ :A a owl:Class . }}"))
                .unwrap();
            ds.ontology()
                .classify(&req, &terminology_request(), &QueryOptions::default())
                .unwrap();
        }
        std::fs::write(&slot_path, &raw_v99).unwrap();
        std::fs::set_permissions(&slot_path, std::fs::Permissions::from_mode(0o000)).unwrap();

        let ds2 = Dataset::open(dir.path()).unwrap();
        ds2.update(&format!("{PREFIXES} INSERT DATA {{ :B a owl:Class . }}"))
            .unwrap();
        let _ = ds2
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default());

        std::fs::set_permissions(&slot_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            std::fs::read(&slot_path).unwrap(),
            raw_v99,
            "unreadable mode-000 future-version file must never be overwritten"
        );
    }
}

#[test]
fn r1_p1_4_excluded_decoding_pre_admits_json_before_value_tree_expansion() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update(&format!("{PREFIXES} INSERT DATA {{ :A a owl:Class . }}"))
        .unwrap();
    let snap = ds.store().snapshot();

    // A 12 KiB JSON array of 4,000 empty objects expands into >160 KiB of `serde_json::Value`
    // nodes before `read_axiom` even rejects it as invalid OWL. A 96 KiB limit fits the parser scratch and I/O buffer, but decoding
    // must trip `Error::BudgetExceeded` before allocating the full `Value` tree (not `Corrupt`).
    let mut big_json = String::with_capacity(13_000);
    big_json.push('[');
    for i in 0..4000 {
        if i > 0 {
            big_json.push(',');
        }
        big_json.push_str("{}");
    }
    big_json.push(']');

    let body = craft_v1_body(
        &ds,
        &snap,
        &[(&big_json, 0, "el", "outside")],
        &[
            (&[sparkles_owl::vocab::OWL_THING], &[], &[]),
            (&[sparkles_owl::vocab::OWL_NOTHING], &[], &[]),
        ],
        &[],
    );
    let slot = persist::SlotKey::terminology(false);
    let slot_path = slot.path_in(dir.path());
    std::fs::create_dir_all(slot_path.parent().unwrap()).unwrap();
    std::fs::write(&slot_path, wrap_spkclsf_v1(&body)).unwrap();

    let tight = QueryOptions {
        max_memory_bytes: Some(96 * 1024),
        ..Default::default()
    };
    let expected = InputKey::of(&ds.ontology(), &OntologyRequest::default(), &snap);
    let err = persist::read_slot(persist::ReadSlotRequest {
        root: dir.path(),
        slot,
        bound_store_id: ds.store().branch_id(),
        snap: &snap,
        head_commit: snap.commit,
        expected_input: &expected,
        opts: &tight,
        pool: None,
    })
    .err()
    .expect("must refuse oversized JSON value tree under tight budget");
    assert!(
        matches!(err, Error::BudgetExceeded(_)),
        "expected BudgetExceeded from pre-admitted JSON decoding, got {err:?}"
    );
}

#[test]
fn r1_neon_p1_1_unpooled_dataset_releases_caller_grant_and_pool_after_reload() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        ds.ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
    }

    // 1. Caller `opts.grant` on an unpooled Dataset must not be pinned in `classify_cache`.
    {
        let ds = Dataset::open(dir.path()).unwrap();
        let pool = QueryPool::new(16 << 20);
        {
            let grant = Arc::new(pool.try_grant(4 << 20).unwrap());
            let r = ds
                .ontology()
                .kept_classification(
                    &req,
                    &KeptQuery::default(),
                    &QueryOptions {
                        grant: Some(grant),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(r.status, Status::Available);
        }
        assert_eq!(
            pool.domain_stats().work_reserved,
            0,
            "unpooled Dataset cache must release caller PoolGrant after reload"
        );
        // Dataset still serves the cached publication.
        assert_eq!(
            ds.ontology()
                .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
                .unwrap()
                .status,
            Status::Available
        );
    }

    // 2. Caller `opts.pool` on an unpooled Dataset must also release all work credit.
    {
        let ds = Dataset::open(dir.path()).unwrap();
        let pool = QueryPool::new(16 << 20);
        let r = ds
            .ontology()
            .kept_classification(
                &req,
                &KeptQuery::default(),
                &QueryOptions {
                    pool: Some(pool.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(r.status, Status::Available);
        assert_eq!(
            pool.domain_stats().work_reserved,
            0,
            "unpooled Dataset cache must release caller QueryPool credit after reload"
        );
    }
}

#[test]
fn r1_neon_p1_2_partial_gap_exclusions_round_trip_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let (id1, excluded1) = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&format!(
            "{PREFIXES}
             PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
             INSERT DATA {{
               :o a owl:Ontology .
               :d a owl:DatatypeProperty .
               :t a rdfs:Datatype ; owl:equivalentClass xsd:integer , xsd:string .
               :small a rdfs:Datatype ;
                 owl:equivalentClass [
                   a rdfs:Datatype ;
                   owl:onDatatype xsd:integer ;
                   owl:withRestrictions ( [ xsd:maxInclusive 5 ] )
                 ] .
               :A a owl:Class ;
                 rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :d ; owl:someValuesFrom :t ] ;
                 rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :d ; owl:someValuesFrom :small ] .
             }}"
        ))
        .unwrap();
        let c = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        assert!(c.retained());
        assert!(
            c.excluded.iter().any(|e| matches!(
                e.gap,
                sparkles_owl::classify::Gap::Partial(why)
                    if why == "another definition of the same datatype supersedes this one"
            )),
            "expected duplicate DatatypeDefinition Gap::Partial exclusion, got {:?}",
            c.excluded.as_slice()
        );
        let page = ds
            .ontology()
            .kept_classification(
                &req,
                &KeptQuery {
                    part: Part::Excluded,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap()
            .page
            .unwrap();
        (c.publication.id, page)
    };

    let ds2 = Dataset::open(dir.path()).unwrap();
    let read = ds2
        .ontology()
        .kept_classification(
            &req,
            &KeptQuery {
                part: Part::Excluded,
                ..Default::default()
            },
            &QueryOptions::default(),
        )
        .unwrap();
    assert_eq!(
        read.status,
        Status::Available,
        "persisted classification with Gap::Partial exclusion must reload cleanly"
    );
    assert_eq!(read.result.unwrap().result_id, id1);
    assert_eq!(
        serde_json::to_value(read.page.unwrap()).unwrap(),
        serde_json::to_value(excluded1).unwrap()
    );
}

#[test]
fn r1_p2_5_work_only_pool_with_caller_grant_does_not_double_charge() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let retained_bytes = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&large_class_hierarchy_update(None, 2500))
            .unwrap();
        let c = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        assert!(c.retained());
        ds.state()
            .classify_cache
            .lock()
            .slot(false, false)
            .entry
            .as_ref()
            .unwrap()
            .retained_bytes as u64
    };
    assert!(
        retained_bytes >= 512 * 1024,
        "test ontology should exceed 512 KiB (got {retained_bytes})"
    );

    // Work-only pool sized strictly between 1x and 2x of the persisted publication.
    let cap = retained_bytes + (retained_bytes / 2);
    assert!(cap < retained_bytes * 2);
    let pool = QueryPool::new(cap);
    {
        let ds = Dataset::open_with(
            dir.path(),
            DatasetOptions {
                pool: Some(pool.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        {
            let grant = Arc::new(pool.try_grant(cap).unwrap());
            let r = ds
                .ontology()
                .kept_classification(
                    &req,
                    &KeptQuery::default(),
                    &QueryOptions {
                        grant: Some(grant),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(r.status, Status::Available);
        }
        let after = pool.domain_stats().work_reserved;
        assert!(
            after > 0 && after <= cap,
            "work-only pool must retain publication credit once (after={after}, cap={cap})"
        );
    }
    assert_eq!(
        pool.domain_stats().work_reserved,
        0,
        "dropping Dataset must release all transferred work credit"
    );
}

#[test]
fn r1_p2_6_mismatched_scope_does_not_consume_reload_budget_and_stays_retryable() {
    let dir = tempfile::tempdir().unwrap();
    let req_a = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:graphA".into())],
        ..Default::default()
    };
    let req_b = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:graphB".into())],
        ..Default::default()
    };
    let id_a = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&large_class_hierarchy_update(Some("urn:graphA"), 2000))
            .unwrap();
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{ GRAPH <urn:graphB> {{ :X a owl:Class . :Y a owl:Class ; rdfs:subClassOf :X . }} }}"
        ))
        .unwrap();
        ds.ontology()
            .classify(&req_a, &terminology_request(), &QueryOptions::default())
            .unwrap()
            .publication
            .id
    };

    // Reopen and query graph B under a tight memory budget (way below graph A's ~500 KiB).
    let ds2 = Dataset::open(dir.path()).unwrap();
    let tight = QueryOptions {
        max_memory_bytes: Some(32 * 1024),
        ..Default::default()
    };
    let b_status = ds2
        .ontology()
        .kept_classification(&req_b, &KeptQuery::default(), &tight)
        .unwrap();
    assert_eq!(
        b_status.status,
        Status::Unavailable,
        "mismatched scope B must not decode A or trip A's memory budget"
    );

    // Later request matching persisted scope A still reloads cleanly!
    let a_status = ds2
        .ontology()
        .kept_classification(&req_a, &KeptQuery::default(), &QueryOptions::default())
        .unwrap();
    assert_eq!(a_status.status, Status::Available);
    assert_eq!(a_status.result.unwrap().result_id, id_a);
}

#[test]
fn r1_p2_7_dl_query_on_other_scope_does_not_suppress_reload_of_persisted_scope() {
    let dir = tempfile::tempdir().unwrap();
    let req_a = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:scopeA".into())],
        ..Default::default()
    };
    let req_b = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:scopeB".into())],
        ..Default::default()
    };
    let id_a = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{
              GRAPH <urn:scopeA> {{ :A a owl:Class . :A1 a owl:Class ; rdfs:subClassOf :A . }}
              GRAPH <urn:scopeB> {{ :B a owl:Class . :B1 a owl:Class ; rdfs:subClassOf :B . }}
            }}"
        ))
        .unwrap();
        ds.ontology()
            .classify(&req_a, &terminology_request(), &QueryOptions::default())
            .unwrap()
            .publication
            .id
    };

    let ds2 = Dataset::open(dir.path()).unwrap();
    let h2 = ds2.ontology();
    let loaded_a = h2
        .kept_classification(&req_a, &KeptQuery::default(), &QueryOptions::default())
        .unwrap();
    assert_eq!(loaded_a.status, Status::Available);
    assert_eq!(loaded_a.result.unwrap().result_id, id_a);

    // Class-answer DL Query on scope B takes a new flight and evicts scope A from memory.
    let mut dlq = DlQueryRequest::new(ClassExpression::Class(Class::new("http://ex.org/B1")));
    dlq.reasoning = DlReasoning::El;
    dlq.answers.instances = false;
    let dl_b = h2.dl_query(&req_b, &dlq, &QueryOptions::default()).unwrap();
    assert!(
        dl_b.superclasses
            .unwrap()
            .contains(&Class::new("http://ex.org/B"))
    );

    // Reading scope A by its original resultId on the SAME open dataset must reload from disk.
    let reloaded_a = h2
        .kept_classification(
            &req_a,
            &KeptQuery {
                result_id: Some(id_a),
                ..Default::default()
            },
            &QueryOptions::default(),
        )
        .unwrap();
    assert_eq!(
        reloaded_a.status,
        Status::Available,
        "DL Query on scope B must not mark slot Loaded without a publication and hide scope A's file"
    );
    assert_eq!(reloaded_a.result.unwrap().result_id, id_a);
}

#[test]
fn r1_p2_8_retained_branch_handle_does_not_recreate_deleted_branch_dir() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update(&sample_ontology_update()).unwrap();
    ds.create_branch("exp", &crate::branch::BranchOptions::default())
        .unwrap();
    let br = ds.branch("exp").unwrap();
    let br_root = br.store().root().unwrap().to_path_buf();
    assert!(br_root.is_dir());

    // Delete the branch while retaining the branch handle `br`.
    ds.delete_branch("exp", true).unwrap();
    assert!(!br_root.exists(), "branch directory was removed");

    // Running classification through the retained branch handle must not recreate `br_root`.
    let _ = br
        .ontology()
        .classify(&req, &terminology_request(), &QueryOptions::default());
    assert!(
        !br_root.exists(),
        "classification on a deleted branch's retained handle must not recreate {}",
        br_root.display()
    );
}

#[test]
fn r1_p2_10_semantic_taxonomy_corruption_and_varint_tenth_byte_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update(&format!("{PREFIXES} INSERT DATA {{ :A a owl:Class . }}"))
        .unwrap();
    let snap = ds.store().snapshot();
    let slot = persist::SlotKey::terminology(false);
    let slot_path = slot.path_in(dir.path());
    std::fs::create_dir_all(slot_path.parent().unwrap()).unwrap();

    let thing = sparkles_owl::vocab::OWL_THING;
    let nothing = sparkles_owl::vocab::OWL_NOTHING;

    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "empty ordinary node",
            craft_v1_body(
                &ds,
                &snap,
                &[],
                &[
                    (&[thing], &[], &[2]),
                    (&[nothing], &[], &[]),
                    (&[], &[0], &[]),
                ],
                &[],
            ),
        ),
        (
            "empty bottom node",
            craft_v1_body(
                &ds,
                &snap,
                &[],
                &[(&[thing], &[], &[]), (&[], &[], &[])],
                &[],
            ),
        ),
        (
            "unsorted node.classes",
            craft_v1_body(
                &ds,
                &snap,
                &[],
                &[
                    (&[thing], &[], &[2]),
                    (&[nothing], &[], &[]),
                    (&["http://ex.org/Z", "http://ex.org/A"], &[0], &[]),
                ],
                &[(2, 1), (2, 0)],
            ),
        ),
        (
            "missing ordinary class in lookup",
            craft_v1_body(
                &ds,
                &snap,
                &[],
                &[
                    (&[thing], &[], &[2]),
                    (&[nothing], &[], &[]),
                    (&["http://ex.org/A"], &[0], &[]),
                ],
                &[],
            ),
        ),
        (
            "non-reciprocal parent/child edges",
            craft_v1_body(
                &ds,
                &snap,
                &[],
                &[
                    (&[thing], &[], &[]),
                    (&[nothing], &[], &[]),
                    (&["http://ex.org/A"], &[0], &[]),
                ],
                &[(2, 0)],
            ),
        ),
        (
            "multi-node cycle",
            craft_v1_body(
                &ds,
                &snap,
                &[],
                &[
                    (&[thing], &[], &[]),
                    (&[nothing], &[], &[]),
                    (&["http://ex.org/A"], &[3], &[3]),
                    (&["http://ex.org/B"], &[2], &[2]),
                ],
                &[(2, 0), (3, 0)],
            ),
        ),
    ];

    let expected = InputKey::of(&ds.ontology(), &OntologyRequest::default(), &snap);
    for (label, body) in cases {
        std::fs::write(&slot_path, wrap_spkclsf_v1(&body)).unwrap();
        let res = persist::read_slot(persist::ReadSlotRequest {
            root: dir.path(),
            slot,
            bound_store_id: ds.store().branch_id(),
            snap: &snap,
            head_commit: snap.commit,
            expected_input: &expected,
            opts: &QueryOptions::default(),
            pool: None,
        });
        assert!(
            matches!(res, Err(Error::Corrupt(_))),
            "case '{label}': expected Error::Corrupt, got {}",
            match res {
                Ok(_) => "Ok(...)".to_string(),
                Err(e) => format!("Err({e:?})"),
            }
        );
    }

    // 7. 10th-byte LEB128 varint overflow (bits above bit 63 set: 9x 0x80 followed by 0x02).
    // Place it in the `generation` string length varint right after `commit` (offset 16+16+16+8 = 56).
    let bad_varint_body = craft_v1_body(
        &ds,
        &snap,
        &[],
        &[(&[thing], &[], &[]), (&[nothing], &[], &[])],
        &[],
    );
    // Replace the `requested` varint (or `generation` length) with 9x 0x80 + 0x02 (= 0 after <<63 truncation!).
    // Truncating 0x02 << 63 yields 0u64 in unfixed read_varint, which passes `read_count(1)`!
    let mut overflow_body = Vec::new();
    overflow_body.extend_from_slice(&bad_varint_body[..56]);
    overflow_body.extend_from_slice(&[0x80; 9]);
    overflow_body.push(0x02); // 10th byte with bit 1 set -> overflows u64, truncates to 0 if unchecked!
    // Skip original generation length + generation bytes so the rest stays valid if unchecked:
    let gen_len = snap.generation.name.len();
    // Wait: if generation becomes "", pin check returns MismatchedPin (Ok) instead of Corrupt!
    overflow_body.extend_from_slice(&bad_varint_body[56 + 1 + gen_len..]);
    std::fs::write(&slot_path, wrap_spkclsf_v1(&overflow_body)).unwrap();
    let res = persist::read_slot(persist::ReadSlotRequest {
        root: dir.path(),
        slot,
        bound_store_id: ds.store().branch_id(),
        snap: &snap,
        head_commit: snap.commit,
        expected_input: &expected,
        opts: &QueryOptions::default(),
        pool: None,
    });
    assert!(
        matches!(res, Err(Error::Corrupt(_))),
        "10th-byte varint overflow (0x02 << 63) must return Error::Corrupt, got {}",
        match res {
            Ok(_) => "Ok(...)".to_string(),
            Err(e) => format!("Err({e:?})"),
        }
    );
    let _ = bad_varint_body.len();
}

#[test]
fn r1_p2_11_dl_query_kept_parity_selective_answers_and_budget() {
    use crate::handles::ontology::dl_query::DlAnswers;

    // 1. Parity against `no_cache: true` baseline across consistent (ordinary, Thing, Nothing,
    //    unsatisfiable, EL-only with exclusions) and inconsistent ontologies.
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        ds.ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        ds.ontology()
            .classify(
                &req,
                &ClassifyRequest {
                    assertions: false,
                    el_only: true,
                    ..Default::default()
                },
                &QueryOptions::default(),
            )
            .unwrap();
    }
    let ds2 = Dataset::open(dir.path()).unwrap();
    let h2 = ds2.ontology();
    let no_cache = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    for el_only in [false, true] {
        for class_iri in [
            "http://ex.org/Dog",
            sparkles_owl::vocab::OWL_THING,
            sparkles_owl::vocab::OWL_NOTHING,
            "http://ex.org/Bad",
        ] {
            let mut q = DlQueryRequest::new(ClassExpression::Class(Class::new(class_iri)));
            q.reasoning = DlReasoning::El;
            q.el_only = el_only;
            q.answers.instances = false;
            let kept_ans = h2.dl_query(&req, &q, &QueryOptions::default()).unwrap();
            let base_ans = h2.dl_query(&req, &q, &no_cache).unwrap();
            assert_eq!(
                kept_ans.consistent, base_ans.consistent,
                "el={el_only} {class_iri}"
            );
            assert_eq!(
                kept_ans.satisfiable, base_ans.satisfiable,
                "el={el_only} {class_iri}"
            );
            assert_eq!(
                kept_ans.equivalents, base_ans.equivalents,
                "el={el_only} {class_iri}"
            );
            assert_eq!(
                kept_ans.superclasses, base_ans.superclasses,
                "el={el_only} {class_iri}"
            );
            assert_eq!(
                kept_ans.direct_superclasses, base_ans.direct_superclasses,
                "el={el_only} {class_iri}"
            );
            assert_eq!(
                kept_ans.subclasses, base_ans.subclasses,
                "el={el_only} {class_iri}"
            );
            assert_eq!(
                kept_ans.direct_subclasses, base_ans.direct_subclasses,
                "el={el_only} {class_iri}"
            );
            assert_eq!(
                kept_ans.reasoning.complete, base_ans.reasoning.complete,
                "el={el_only} {class_iri}"
            );
            assert_eq!(
                kept_ans.reasoning.gaps, base_ans.reasoning.gaps,
                "el={el_only} {class_iri}"
            );
        }
    }

    // Inconsistent ontology parity.
    let dir_inc = tempfile::tempdir().unwrap();
    {
        let ds = Dataset::open(dir_inc.path()).unwrap();
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{
              :o a owl:Ontology .
              :A a owl:Class ; owl:equivalentClass owl:Thing ; rdfs:subClassOf owl:Nothing .
            }}"
        ))
        .unwrap();
        ds.ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
    }
    {
        let ds2 = Dataset::open(dir_inc.path()).unwrap();
        let h2 = ds2.ontology();
        let mut q = DlQueryRequest::new(ClassExpression::Class(Class::new("http://ex.org/A")));
        q.reasoning = DlReasoning::El;
        q.answers.instances = false;
        let kept_ans = h2.dl_query(&req, &q, &QueryOptions::default()).unwrap();
        let base_ans = h2.dl_query(&req, &q, &no_cache).unwrap();
        assert_eq!(kept_ans.consistent, Some(false));
        assert_eq!(kept_ans.consistent, base_ans.consistent);
        assert_eq!(kept_ans.satisfiable, base_ans.satisfiable);
        assert_eq!(kept_ans.equivalents, base_ans.equivalents);
        assert_eq!(kept_ans.superclasses, base_ans.superclasses);
        assert_eq!(kept_ans.subclasses, base_ans.subclasses);
    }

    // 2. Selective answers on a warm kept taxonomy must skip unrequested descendant walks.
    let dir_big = tempfile::tempdir().unwrap();
    let ds_big = Dataset::open(dir_big.path()).unwrap();
    ds_big
        .update(&large_class_hierarchy_update(None, 800))
        .unwrap();
    ds_big
        .ontology()
        .classify(&req, &terminology_request(), &QueryOptions::default())
        .unwrap();

    // Open ontology once so we test `dl_query_opened` directly under a tight memory budget
    // that fits `direct_superclasses` (empty for owl:Thing!) but cannot fit 800 descendants.
    let opened = ds_big
        .ontology()
        .open(&req, &QueryOptions::default())
        .unwrap();
    let mut q_direct = DlQueryRequest::new(ClassExpression::Class(Class::thing()));
    q_direct.reasoning = DlReasoning::El;
    q_direct.answers = DlAnswers {
        equivalents: false,
        superclasses: false,
        direct_superclasses: true,
        subclasses: false,
        direct_subclasses: false,
        instances: false,
    };
    let tight = QueryOptions {
        max_memory_bytes: Some(16 * 1024),
        ..Default::default()
    };
    let ans_direct = ds_big
        .ontology()
        .dl_query_opened(opened, &req, &q_direct, &tight)
        .unwrap();
    assert_eq!(ans_direct.direct_superclasses, Some(Vec::new()));

    // Requesting all 800 subclasses under the same tight 16 KiB budget must fail with BudgetExceeded.
    let opened2 = ds_big
        .ontology()
        .open(&req, &QueryOptions::default())
        .unwrap();
    let mut q_sub = DlQueryRequest::new(ClassExpression::Class(Class::thing()));
    q_sub.reasoning = DlReasoning::El;
    q_sub.answers = DlAnswers {
        equivalents: false,
        superclasses: false,
        direct_superclasses: false,
        subclasses: true,
        direct_subclasses: false,
        instances: false,
    };
    let err = match ds_big
        .ontology()
        .dl_query_opened(opened2, &req, &q_sub, &tight)
    {
        Err(e) => e,
        Ok(_) => panic!("expected BudgetExceeded for 800 subclasses under 16 KiB budget"),
    };
    assert!(matches!(err, Error::BudgetExceeded(_)), "{err:?}");
}

#[test]
fn r1_p2_12_sidecar_write_respects_dataset_quota_and_disk_reserve() {
    let req = OntologyRequest::default();

    // 1. Dataset quota with headroom for small RDF writes but not the ~35 KiB sidecar.
    {
        let dir = tempfile::tempdir().unwrap();
        {
            let ds = Dataset::open(dir.path()).unwrap();
            ds.update(&large_class_hierarchy_update(None, 500)).unwrap();
            // Create `quota.json` before reopening so background compaction/setup is settled.
            ds.store().set_quota(Some(u64::MAX)).unwrap();
        }
        let ds = Dataset::open(dir.path()).unwrap();
        ds.store().invalidate_quota();
        let used_before = ds.store().quota().used_bytes;
        let quota_limit = used_before + 8192;
        ds.store().set_quota(Some(quota_limit)).unwrap();

        let c = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        assert!(
            c.retained(),
            "classification still succeeds in memory when sidecar does not fit quota"
        );
        let slot_path = persist::SlotKey::terminology(false).path_in(dir.path());
        assert!(
            !slot_path.exists(),
            "sidecar file must not be written when it exceeds dataset quota"
        );
        let used_after = ds.store().quota().used_bytes;
        assert!(
            used_after <= quota_limit,
            "dataset disk usage must remain within quota (used_after={used_after}, quota_limit={quota_limit}, used_before={used_before})"
        );
        // Unrelated small RDF write still fits within the remaining quota headroom.
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{ :Extra a owl:Class . }}"
        ))
        .unwrap();
    }

    // 2. Free-space reserve refusal preserves the in-memory classification without writing sidecar.
    {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open_with(
            dir.path(),
            DatasetOptions {
                store: StoreOptions {
                    min_free_disk_bytes: Some(u64::MAX / 2),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        // Open without reserve first to load data, then reopen with reserve.
        drop(ds);
        {
            let ds_init = Dataset::open(dir.path()).unwrap();
            ds_init.update(&sample_ontology_update()).unwrap();
        }
        let ds = Dataset::open_with(
            dir.path(),
            DatasetOptions {
                store: StoreOptions {
                    min_free_disk_bytes: Some(u64::MAX / 2),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        let c = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        assert!(c.retained());
        assert!(
            !persist::SlotKey::terminology(false)
                .path_in(dir.path())
                .exists(),
            "sidecar file must not be written when min_free_disk_bytes reserve cannot be satisfied"
        );
    }
}

#[test]
fn r1_neon_p2_1_classify_kept_enforces_snapshot_pin_uniformly() {
    use crate::history::At;

    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let commit1 = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&format!("{PREFIXES} INSERT DATA {{ :A a owl:Class . }}"))
            .unwrap();
        let c1 = ds
            .ontology()
            .classify(&req, &terminology_request(), &QueryOptions::default())
            .unwrap();
        let commit1 = c1.publication.source.commit;
        // Advance to commit 2 without classifying commit 2 so persisted file stays at commit 1.
        ds.update(&format!("{PREFIXES} INSERT DATA {{ :B a owl:Class . }}"))
            .unwrap();
        commit1
    };

    // Tamper `quad_count` in the persisted commit-1 file (recomputing valid SHA-256).
    let slot_path = persist::SlotKey::terminology(false).path_in(dir.path());
    let raw = std::fs::read(&slot_path).unwrap();
    let mut body = raw[52..].to_vec();
    // Offset of generation length is 56 (16+16+16+8); skip varint + generation bytes to reach quad_count.
    let gen_len = body[56] as usize;
    let quad_count_off = 56 + 1 + gen_len;
    let old_qc = u64::from_le_bytes(body[quad_count_off..quad_count_off + 8].try_into().unwrap());
    body[quad_count_off..quad_count_off + 8].copy_from_slice(&(old_qc + 99).to_le_bytes());
    std::fs::write(&slot_path, wrap_spkclsf(persist::VERSION, &body)).unwrap();

    // Reopen at head (commit 2): head read loads the commit-1 file (skipping quad_count check
    // because commit 1 != head). Then `classify` at `At::Commit(commit1)` MUST reject the
    // mismatched quad_count rather than reusing it!
    let ds2 = Dataset::open(dir.path()).unwrap();
    let head_read = ds2
        .ontology()
        .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
        .unwrap();
    assert_eq!(head_read.status, Status::Mismatch);
    assert_eq!(head_read.stale_commit, Some(commit1));

    let req_c1 = OntologyRequest {
        at: Some(At::Commit(commit1)),
        ..Default::default()
    };
    let c = ds2
        .ontology()
        .classify(
            &req_c1,
            &ClassifyRequest {
                assertions: false,
                ..Default::default()
            },
            &QueryOptions::default(),
        )
        .unwrap();
    assert!(
        !c.reused,
        "classify at At::Commit({commit1}) must enforce SnapshotPin quad_count and not reuse tampered publication"
    );
}

#[test]
fn r3_p1_typed_exclusion_conversion_honors_cancellation_and_deadline() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let snap = ds.store().snapshot();
    let classes: Vec<_> = (0..3000).map(|i| format!("urn:class:{i}")).collect();
    let json = serde_json::json!({"type": "EquivalentClasses", "classes": classes}).to_string();
    let body = craft_v1_body(
        &ds,
        &snap,
        &[(&json, 0, "el", "outside")],
        &[
            (&[sparkles_owl::vocab::OWL_THING], &[], &[]),
            (&[sparkles_owl::vocab::OWL_NOTHING], &[], &[]),
        ],
        &[],
    );
    let slot = persist::SlotKey::terminology(false);
    let path = slot.path_in(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, wrap_spkclsf_v1(&body)).unwrap();
    let expected = InputKey::of(&ds.ontology(), &OntologyRequest::default(), &snap);

    let mut outcomes = Vec::new();
    for timed in [false, true] {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let deadline = timed.then(|| Instant::now() + Duration::from_millis(500));
        persist::TYPED_DECODE_POLL.with(|hook| {
            let mut polls = 0;
            *hook.borrow_mut() = Some(Box::new(move || {
                polls += 1;
                if polls == 3 {
                    if let Some(deadline) = deadline {
                        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                    } else {
                        flag.store(true, Ordering::Relaxed);
                    }
                }
            }));
        });
        let opts = QueryOptions {
            cancel: Some(cancel),
            deadline,
            ..Default::default()
        };
        let outcome = persist::read_slot(persist::ReadSlotRequest {
            root: dir.path(),
            slot,
            bound_store_id: ds.store().branch_id(),
            snap: &snap,
            head_commit: snap.commit,
            expected_input: &expected,
            opts: &opts,
            pool: None,
        });
        persist::TYPED_DECODE_POLL.with(|hook| hook.borrow_mut().take());
        outcomes.push(outcome.err());
    }
    assert!(
        matches!(outcomes[0], Some(Error::Cancelled)),
        "{:?}",
        outcomes[0]
    );
    assert!(
        matches!(outcomes[1], Some(Error::Timeout)),
        "{:?}",
        outcomes[1]
    );
}

fn r3_superseded_flight_preserves_sidecar(compact: bool) {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update(&format!("{PREFIXES} INSERT DATA {{ :A a owl:Class . }}"))
        .unwrap();
    let req = OntologyRequest::default();
    let c = terminology_request();
    let opts = QueryOptions::default();
    ds.ontology().classify(&req, &c, &opts).unwrap();
    let path = persist::SlotKey::terminology(false).path_in(dir.path());
    let old_bytes = std::fs::read(&path).unwrap();
    ds.update(&format!(
        "{PREFIXES} INSERT DATA {{ GRAPH <urn:b> {{ :B a owl:Class . }} }}"
    ))
    .unwrap();
    let before = ds.store().snapshot();
    let hooked = ds.clone();
    persist::AFTER_STAGE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            if compact {
                hooked.store().compact().unwrap();
            } else {
                hooked
                    .update(&format!("{PREFIXES} INSERT DATA {{ :C a owl:Class . }}"))
                    .unwrap();
            }
        }));
    });
    let req_b = OntologyRequest {
        graphs: vec![GraphRef::Named("urn:b".into())],
        ..Default::default()
    };
    let stale = ds.ontology().classify(&req_b, &c, &opts).unwrap();
    let head = ds.store().snapshot();
    assert_eq!(stale.publication.source.commit, before.commit);
    if compact {
        assert_eq!(head.commit, before.commit);
        assert_ne!(head.generation.name, before.generation.name);
    } else {
        assert!(head.commit > before.commit);
    }
    assert!(
        std::fs::read(path).unwrap() == old_bytes,
        "superseded flight replaced the disk slot"
    );
    assert!(
        !stale.retained(),
        "superseded flight advertised a retained classification"
    );
}

#[test]
fn r3_p2_head_commit_advance_after_flight_preserves_sidecar() {
    r3_superseded_flight_preserves_sidecar(false);
}

#[test]
fn r3_p2_head_generation_advance_after_flight_preserves_sidecar() {
    r3_superseded_flight_preserves_sidecar(true);
}

#[test]
fn r3_p2_oversized_scope_prefix_mismatch_does_not_consume_reload_budget() {
    let dir = tempfile::tempdir().unwrap();
    let graph = format!("urn:{}", "a".repeat(40 * 1024));
    let req_a = OntologyRequest {
        graphs: vec![GraphRef::Named(graph)],
        ..Default::default()
    };
    let req_b = OntologyRequest::default();
    let id = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.ontology()
            .classify(&req_a, &terminology_request(), &QueryOptions::default())
            .unwrap()
            .publication
            .id
    };
    let ds = Dataset::open(dir.path()).unwrap();
    let tight = QueryOptions {
        max_memory_bytes: Some(16 * 1024),
        ..Default::default()
    };
    let b = ds
        .ontology()
        .kept_classification(&req_b, &KeptQuery::default(), &tight)
        .unwrap();
    assert_eq!(b.status, Status::Unavailable);
    let a = ds
        .ontology()
        .kept_classification(&req_a, &KeptQuery::default(), &QueryOptions::default())
        .unwrap();
    assert_eq!(a.status, Status::Available);
    assert_eq!(a.result.unwrap().result_id, id);
}

#[test]
fn r3_p2_overlapping_main_and_branch_sidecars_share_quota() {
    use std::sync::mpsc;
    use std::time::Duration;

    let slot = persist::SlotKey::terminology(false);
    let update = large_class_hierarchy_update(None, 500);
    let sidecar_size = {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&update).unwrap();
        ds.ontology()
            .classify(
                &OntologyRequest::default(),
                &terminology_request(),
                &QueryOptions::default(),
            )
            .unwrap();
        std::fs::metadata(slot.path_in(dir.path())).unwrap().len()
    };

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    ds.update(&update).unwrap();
    ds.create_branch("exp", &crate::branch::BranchOptions::default())
        .unwrap();
    let branch = ds.branch("exp").unwrap();
    // Flush queued background change-log writes before measuring quota baseline and limit
    // so the async changelog worker cannot grow disk usage mid-staging and push main over
    // quota before its AFTER_STAGE hook runs.
    ds.store().flush_change_log().unwrap();
    branch.store().flush_change_log().unwrap();
    let main_path = slot.path_in(ds.store().root().unwrap());
    let branch_path = slot.path_in(branch.store().root().unwrap());
    ds.store().set_quota(Some(u64::MAX)).unwrap();
    ds.store().invalidate_quota();
    let limit = ds.store().quota().used_bytes + sidecar_size + sidecar_size / 2;
    ds.store().set_quota(Some(limit)).unwrap();
    // Changing the configured limit also changes the size of quota.json.
    ds.store().invalidate_quota();
    let baseline = ds.store().quota().used_bytes;

    let timeout = Duration::from_secs(60);
    let (branch_ready, wait_ready) = mpsc::channel();
    let (main_staged, wait_main) = mpsc::channel();
    let (branch_done, wait_branch) = mpsc::channel();
    let classify = |ds: &Dataset| {
        ds.ontology()
            .classify(
                &OntologyRequest::default(),
                &terminology_request(),
                &QueryOptions::default(),
            )
            .unwrap()
    };
    let (peak, main_staged_bytes) = std::thread::scope(|scope| {
        let ds = &ds;
        let main = scope.spawn(move || {
            persist::BEFORE_STAGE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    wait_ready.recv_timeout(timeout).unwrap();
                }));
            });
            // Pause the main stage before publication, while its temp file exists.
            let observed = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let seen = observed.clone();
            let store = ds.clone();
            persist::AFTER_STAGE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    store.store().invalidate_quota();
                    let value = store.store().quota().used_bytes;
                    seen.store(value, std::sync::atomic::Ordering::Relaxed);
                    main_staged.send(()).unwrap();
                    wait_branch.recv_timeout(timeout).unwrap();
                }));
            });
            let result = classify(ds);
            assert!(result.retained());
            observed.load(std::sync::atomic::Ordering::Relaxed)
        });
        let observed = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let seen = observed.clone();
        let store = branch.clone();
        persist::BEFORE_STAGE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                branch_ready.send(()).unwrap();
                wait_main.recv_timeout(timeout).unwrap();
            }));
        });
        persist::AFTER_STAGE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                store.store().invalidate_quota();
                seen.store(
                    store.store().quota().used_bytes,
                    std::sync::atomic::Ordering::Relaxed,
                );
            }));
        });
        let result = classify(&branch);
        branch_done.send(()).unwrap();
        persist::AFTER_STAGE.with(|hook| hook.borrow_mut().take());
        assert!(result.retained());
        (
            observed.load(std::sync::atomic::Ordering::Relaxed),
            main.join().unwrap(),
        )
    });
    assert!(
        main_staged_bytes > baseline,
        "quota missed the staged main sidecar"
    );
    assert!(
        peak <= limit,
        "overlapping staging used {peak} bytes against {limit}"
    );
    let main_size = std::fs::metadata(&main_path).unwrap().len();
    assert!(!branch_path.exists());
    assert_eq!(ds.store().quota().used_bytes, baseline + main_size);
    for path in [&main_path, &branch_path] {
        let dir = path.parent().unwrap();
        if dir.exists() {
            assert!(
                std::fs::read_dir(dir).unwrap().all(|e| !e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".tmp-"))
            );
        }
    }
}

fn r3_taxonomy_consistency_mismatch(consistent: bool) {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let snap = ds.store().snapshot();
    let thing = sparkles_owl::vocab::OWL_THING;
    let nothing = sparkles_owl::vocab::OWL_NOTHING;
    let mut body = if consistent {
        craft_v1_body(
            &ds,
            &snap,
            &[],
            &[(&[], &[], &[]), (&[nothing, thing], &[], &[])],
            &[],
        )
    } else {
        craft_v1_body(
            &ds,
            &snap,
            &[],
            &[(&[thing], &[], &[]), (&[nothing], &[], &[])],
            &[],
        )
    };
    if !consistent {
        assert!(snap.generation.name.len() < 128);
        let flags = 3 * 16 + 8 + 1 + snap.generation.name.len() + 2 * 8;
        body[flags] &= !(1 << 4);
        body[flags + 4] = 1; // Keep the enum consistent with the mutated flag.
    }
    let slot = persist::SlotKey::terminology(false);
    let path = slot.path_in(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, wrap_spkclsf_v1(&body)).unwrap();
    let expected = InputKey::of(&ds.ontology(), &OntologyRequest::default(), &snap);
    let outcome = persist::read_slot(persist::ReadSlotRequest {
        root: dir.path(),
        slot,
        bound_store_id: ds.store().branch_id(),
        snap: &snap,
        head_commit: snap.commit,
        expected_input: &expected,
        opts: &QueryOptions::default(),
        pool: None,
    });
    assert!(
        matches!(outcome, Err(Error::Corrupt(_))),
        "contradictory consistency bit was not rejected"
    );
}

#[test]
fn r3_p2_empty_top_cannot_report_consistent() {
    r3_taxonomy_consistency_mismatch(true);
}

#[test]
fn r3_p2_populated_top_cannot_report_inconsistent() {
    r3_taxonomy_consistency_mismatch(false);
}

#[test]
fn r3_p2_wide_kept_answer_polls_while_ordering_classes() {
    use super::super::dl_query::{BEFORE_KEPT_SORT, DlAnswers};
    use std::sync::atomic::Ordering;

    let ds = Dataset::memory();
    ds.update(&large_class_hierarchy_update(None, 1500))
        .unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    ds.ontology()
        .classify(&req, &terminology_request(), &opts)
        .unwrap();
    let opened = ds.ontology().open(&req, &opts).unwrap();
    let mut q = DlQueryRequest::new(ClassExpression::Class(Class::thing()));
    q.reasoning = DlReasoning::El;
    q.answers = DlAnswers {
        subclasses: true,
        ..DlAnswers::none()
    };
    let flag = Arc::new(AtomicBool::new(false));
    let cancel = flag.clone();
    BEFORE_KEPT_SORT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |count| {
            assert!(count >= 1500);
            flag.store(true, Ordering::Relaxed);
        }));
    });
    let result = ds.ontology().dl_query_opened(
        opened,
        &req,
        &q,
        &QueryOptions {
            cancel: Some(cancel),
            ..opts
        },
    );
    BEFORE_KEPT_SORT.with(|hook| hook.borrow_mut().take());
    assert!(
        matches!(result, Err(Error::Cancelled)),
        "ordering a wide kept answer ignored cancellation"
    );
}

fn r4_consistency_fixture(consistent: bool, tag: u8) -> Result<persist::LoadOutcome> {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let snap = ds.store().snapshot();
    let thing = sparkles_owl::vocab::OWL_THING;
    let nothing = sparkles_owl::vocab::OWL_NOTHING;
    let top: &[&str] = if consistent { &[thing] } else { &[] };
    let bottom: &[&str] = if consistent {
        &[nothing]
    } else {
        &[nothing, thing]
    };
    let mut body = craft_v1_body(&ds, &snap, &[], &[(top, &[], &[]), (bottom, &[], &[])], &[]);
    assert!(snap.generation.name.len() < 128);
    let flags = 3 * 16 + 8 + 1 + snap.generation.name.len() + 2 * 8;
    if !consistent {
        body[flags] &= !(1 << 4);
    }
    if tag == 2 {
        body[flags] &= !(1 << 5); // Unknown can be reported by an incomplete classification.
    }
    assert_eq!(body[flags + 4], 0);
    body[flags + 4] = tag;
    let slot = persist::SlotKey::terminology(false);
    let path = slot.path_in(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, wrap_spkclsf_v1(&body)).unwrap();
    let expected = InputKey::of(&ds.ontology(), &OntologyRequest::default(), &snap);
    persist::read_slot(persist::ReadSlotRequest {
        root: dir.path(),
        slot,
        bound_store_id: ds.store().branch_id(),
        snap: &snap,
        head_commit: snap.commit,
        expected_input: &expected,
        opts: &QueryOptions::default(),
        pool: None,
    })
}

#[test]
fn r4_consistent_bit_rejects_inconsistent_enum() {
    assert!(
        matches!(r4_consistency_fixture(true, 1), Err(Error::Corrupt(_))),
        "inconsistent enum passed reload with a consistent taxonomy and bit"
    );
}

#[test]
fn r4_inconsistent_bit_rejects_consistent_enum() {
    assert!(matches!(
        r4_consistency_fixture(false, 1),
        Ok(persist::LoadOutcome::Loaded(_))
    ));
    assert!(
        matches!(r4_consistency_fixture(false, 0), Err(Error::Corrupt(_))),
        "consistent enum passed reload with an inconsistent taxonomy and bit"
    );
}

#[test]
fn r4_unknown_consistency_round_trips() {
    for consistent in [true, false] {
        let Ok(persist::LoadOutcome::Loaded(loaded)) = r4_consistency_fixture(consistent, 2) else {
            panic!("unknown consistency should be accepted for consistent={consistent}");
        };
        assert_eq!(
            loaded.classification.consistency,
            sparkles_owl::classify::Consistency::Unknown
        );
        assert_eq!(loaded.classification.consistent, consistent);
    }
}

#[test]
fn r4_reload_stops_inside_retained_exclusion_sizing() {
    use std::sync::atomic::Ordering;

    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let snap = ds.store().snapshot();
    let classes: Vec<_> = (0..3000).map(|i| format!("urn:class:{i}")).collect();
    let json = serde_json::json!({
        "type": "EquivalentClasses",
        "classes": ["urn:outer", serde_json::json!({"type": "ObjectIntersectionOf", "classes": classes})]
    }).to_string();
    let body = craft_v1_body(
        &ds,
        &snap,
        &[(&json, 0, "el", "outside")],
        &[
            (&[sparkles_owl::vocab::OWL_THING], &[], &[]),
            (&[sparkles_owl::vocab::OWL_NOTHING], &[], &[]),
        ],
        &[],
    );
    let slot = persist::SlotKey::terminology(false);
    let path = slot.path_in(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, wrap_spkclsf_v1(&body)).unwrap();
    let expected = InputKey::of(&ds.ontology(), &OntologyRequest::default(), &snap);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    persist::RETAINED_EXCLUSION_POLL.with(|hook| {
        let mut polls = 0;
        *hook.borrow_mut() = Some(Box::new(move || {
            polls += 1;
            if polls == 3 {
                flag.store(true, Ordering::Relaxed);
            }
        }));
    });
    let result = ds.ontology().ensure_kept_loaded(
        &snap,
        slot,
        &expected,
        &QueryOptions {
            cancel: Some(cancel),
            ..Default::default()
        },
    );
    persist::RETAINED_EXCLUSION_POLL.with(|hook| hook.borrow_mut().take());
    assert!(
        matches!(result, Err(Error::Cancelled)),
        "retained exclusion sizing did not stop"
    );
    let cache = ds.state().classify_cache.lock();
    assert!(cache.slot_for(slot).publication.is_none());
}

#[test]
fn r4_kept_order_polls_within_long_iri_prefixes() {
    use super::super::dl_query::{KEPT_SORT_CHUNK, sort_kept_classes};
    use std::sync::atomic::Ordering;

    thread_local! {
        static CONTROL: std::cell::RefCell<(usize, Arc<AtomicBool>)> = Default::default();
    }

    let prefix = "urn:".to_owned() + &"x".repeat(256 * 1024);
    let small = Class::new(format!("{prefix}a"));
    let large = Class::new(format!("{prefix}z"));
    // With two elements, the sorted input exercises the prepass and the reversed
    // input also reaches the heap. Two long comparisons each consume multiple chunks.
    for (classes, stop_at) in [
        ([small.clone(), large.clone()], 2),
        ([large.clone(), small.clone()], 7),
    ] {
        let mut classes = classes;
        let flag = Arc::new(AtomicBool::new(false));
        CONTROL.with(|state| *state.borrow_mut() = (stop_at, flag.clone()));
        KEPT_SORT_CHUNK.set(Some(|| {
            CONTROL.with(|state| {
                let (remaining, flag) = &mut *state.borrow_mut();
                *remaining -= 1;
                if *remaining == 0 {
                    flag.store(true, Ordering::Relaxed);
                }
            });
        }));
        let result = sort_kept_classes(
            &mut classes,
            &QueryOptions {
                cancel: Some(flag),
                ..Default::default()
            },
        );
        KEPT_SORT_CHUNK.set(None);
        assert!(
            matches!(result, Err(Error::Cancelled)),
            "long IRI comparison did not stop"
        );
    }
    let mut classes = [large.clone(), small.clone()];
    sort_kept_classes(&mut classes, &QueryOptions::default()).unwrap();
    assert_eq!(classes, [small, large]);
}

#[test]
fn reloaded_result_preserves_browsing_parts_and_pin() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let (id, parts) = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{
            :a a owl:ObjectProperty ; rdfs:subPropertyOf :b . :b a owl:ObjectProperty .
            :x a owl:DatatypeProperty ; rdfs:subPropertyOf :y . :y a owl:DatatypeProperty .
            :fido a owl:NamedIndividual, :Dog .
        }}"
        ))
        .unwrap();
        let c = ds
            .ontology()
            .classify(
                &req,
                &ClassifyRequest {
                    assertions: true,
                    ..terminology_request()
                },
                &opts,
            )
            .unwrap();
        (c.publication.id, c.publication.entailments.clone())
    };
    assert!(
        parts
            .individuals
            .as_ref()
            .is_some_and(|i| !i.members.is_empty())
    );
    let ds = Dataset::open(dir.path()).unwrap();
    let h = ds.ontology();
    for (part, about) in [
        (Part::ObjectParents, "a"),
        (Part::DataParents, "x"),
        (Part::Types, "fido"),
        (Part::Members, "Dog"),
    ] {
        let result = h
            .kept_classification(
                &req,
                &KeptQuery {
                    assertions: true,
                    part,
                    about: Some(format!("http://ex.org/{about}")),
                    result_id: Some(id),
                    ..Default::default()
                },
                &opts,
            )
            .unwrap();
        assert!(result.page.unwrap().total > 0, "{part:?}");
    }
    let c = h
        .classify(
            &req,
            &ClassifyRequest {
                assertions: true,
                ..terminology_request()
            },
            &opts,
        )
        .unwrap();
    assert!(c.reused);
    assert_eq!(c.publication.entailments, parts);
}

#[test]
fn edited_el_coverage_preserves_dirty_and_clean_classes_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let request = ClassifyRequest {
        el_only: true,
        ..terminology_request()
    };
    let id = {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        let before = ds.ontology().classify(&req, &request, &opts).unwrap();
        let dog = Class::new("http://ex.org/Dog");
        assert!(!before.classification.incomplete.contains(&dog));
        ds.update(&format!(
            "{PREFIXES} INSERT DATA {{ :Dog rdfs:subClassOf :Heart }}"
        ))
        .unwrap();
        let after = ds.ontology().classify(&req, &request, &opts).unwrap();
        assert!(after.retained());
        assert!(after.classification.incomplete.contains(&dog));
        after.publication.id
    };
    let ds = Dataset::open(dir.path()).unwrap();
    for (name, dirty) in [("Dog", true), ("Heart", true), ("Plant", false)] {
        let kept = ds
            .ontology()
            .kept_classification(
                &req,
                &KeptQuery {
                    assertions: false,
                    el_only: true,
                    about: Some(format!("http://ex.org/{name}")),
                    ..Default::default()
                },
                &opts,
            )
            .unwrap();
        assert_eq!(kept.result.unwrap().result_id, id);
        assert_eq!(kept.entity.unwrap().incomplete, Some(dirty), "{name}");
    }
}

#[test]
fn invalid_v2_browsing_status_is_refused_even_with_a_valid_checksum() {
    let dir = tempfile::tempdir().unwrap();
    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let slot = persist::SlotKey::terminology(false);
    let path = slot.path_in(dir.path());
    {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(&sample_ontology_update()).unwrap();
        ds.ontology()
            .classify(&req, &terminology_request(), &opts)
            .unwrap();
    }
    let raw = std::fs::read(&path).unwrap();
    assert_eq!(&raw[8..12], &2u32.to_le_bytes());
    let mut body = raw[52..].to_vec();
    assert_eq!(body.pop(), Some(3));
    body.push(255);
    std::fs::write(&path, wrap_spkclsf(2, &body)).unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let snap = ds.store().snapshot();
    let expected = InputKey::of(&ds.ontology(), &req, &snap);
    let result = persist::read_slot(persist::ReadSlotRequest {
        root: dir.path(),
        slot,
        bound_store_id: ds.store().branch_id(),
        snap: &snap,
        head_commit: snap.commit,
        expected_input: &expected,
        opts: &opts,
        pool: None,
    });
    assert!(matches!(result, Err(Error::Corrupt(_))));
}
