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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
            .unwrap();
        assert!(c_default.retained());
        assert!(!c_default.reused);

        let c_el = h
            .classify(
                &req,
                &ClassifyRequest {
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

    // Subsequent classify() (both assertions: false and default assertions: true) reuses
    // the reloaded classification without reclassifying!
    let reused_term = h2
        .classify(
            &req,
            &ClassifyRequest {
                assertions: false,
                ..Default::default()
            },
            &QueryOptions::default(),
        )
        .unwrap();
    assert!(reused_term.reused);
    assert_eq!(reused_term.publication.id, meta_default.result_id);

    let reused_default = h2
        .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
        .unwrap();
    assert!(reused_default.reused);
    assert_eq!(reused_default.publication.id, meta_default.result_id);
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
            &ClassifyRequest::default(),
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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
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

    let err_classify =
        match h2.classify(&req, &ClassifyRequest::default(), &QueryOptions::default()) {
            Ok(_) => panic!("expected Unsupported from classify on unknown version"),
            Err(e) => e,
        };
    assert!(
        matches!(err_classify, Error::Unsupported(_)),
        "{err_classify:?}"
    );

    // Direct write_slot also refuses to overwrite an unknown-version file.
    let err_write = persist::write_slot(
        dir.path(),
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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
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
        let direct = persist::read_slot(
            dir.path(),
            persist::SlotKey::terminology(false),
            ds.store().branch_id(),
            &snap,
            snap.commit,
            &QueryOptions::default(),
            None,
        );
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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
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
            .classify(
                &g_req,
                &ClassifyRequest::default(),
                &QueryOptions::default(),
            )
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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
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
            .classify(&req, &ClassifyRequest::default(), &QueryOptions::default())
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
            .slot(false)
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
