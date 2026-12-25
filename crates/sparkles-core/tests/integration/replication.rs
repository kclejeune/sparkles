//! Engine-level integration tests for F10 Phase 2a replication.

use oxrdf::{BlankNode, GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term, Triple};
use sparkles_core::commit::CommitKind;
use sparkles_core::error::Error;
use sparkles_core::guard::WriteOptions;
use sparkles_core::history::At;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::patch::PatchWriter;
use sparkles_core::replication::{
    CAPTURE_MANIFEST_FORMAT, CaptureCommitInfo, CaptureDatasetInfo, CaptureFileEntry,
    CaptureManifest, EnvelopeVariant, LineageCheck, LineageEntry, PendingBatch, PendingBatchEntry,
    PendingGenerationAdoption, PendingLineageAdoption, PendingPromotion, PrimaryRef,
    REPLICATION_FORMAT, REPLICATION_RECORD_FORMAT, ReplicatedCommit, ReplicationEnvelope, Role,
    check_lineage, compute_envelope_hash, hex_encode, read_envelopes, read_replication_file,
    write_envelope, write_replication_file,
};
use sparkles_core::store::{DiffOp, DiffOptions, PatchOptions, Store, StoreOptions};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

fn ex(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("http://example.org/{local}"))
}

fn quad(s: &str, p: &str, o: &str) -> Quad {
    Quad::new(
        NamedOrBlankNode::NamedNode(ex(s)),
        ex(p),
        Term::Literal(Literal::new_simple_literal(o)),
        GraphName::DefaultGraph,
    )
}

fn quad_in(g: &str, s: &str, p: &str, o: &str) -> Quad {
    Quad::new(
        NamedOrBlankNode::NamedNode(ex(s)),
        ex(p),
        Term::Literal(Literal::new_simple_literal(o)),
        GraphName::NamedNode(ex(g)),
    )
}

fn insert_quad(store: &Store, q: &Quad, message: Option<&str>) {
    let opts = WriteOptions {
        message: message.map(Arc::from),
        ..WriteOptions::default()
    };
    let mut w = store.try_write_with(CommitKind::Update, opts).unwrap();
    let ids = [
        w.intern(&q.subject.clone().into()).unwrap(),
        w.intern(&q.predicate.clone().into()).unwrap(),
        w.intern(&q.object).unwrap(),
        match &q.graph_name {
            GraphName::DefaultGraph => sparkles_core::id::Id::DEFAULT_GRAPH,
            GraphName::NamedNode(n) => w.intern(&n.clone().into()).unwrap(),
            GraphName::BlankNode(b) => w.intern(&b.clone().into()).unwrap(),
        },
    ];
    w.insert(ids).unwrap();
    w.commit().unwrap();
}

fn dump_quads(store: &Store) -> BTreeSet<String> {
    let mut buf = Vec::new();
    store.dump_nquads(&mut buf).unwrap();
    String::from_utf8(buf)
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Materialize a live `replication_capture` from `src` into `dst` (keeping dataset identity).
fn materialize_capture(src: &Store, dst: &Path) {
    let cap = src.replication_capture("test-seed").unwrap();
    std::fs::create_dir_all(dst).unwrap();
    for f in &cap.files {
        let out_path = dst.join(&f.path);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut buf = vec![0u8; f.len as usize];
        let mut off = 0u64;
        while off < f.len {
            let n = f.read_at(off, &mut buf[off as usize..]).unwrap();
            if n == 0 {
                break;
            }
            off += n as u64;
        }
        std::fs::write(&out_path, &buf[..off as usize]).unwrap();
    }
}

fn clone_via_capture(src: &Store, dst: &Path) -> Store {
    materialize_capture(src, dst);
    Store::open(dst, StoreOptions::default()).unwrap()
}

fn primary_ref() -> PrimaryRef {
    PrimaryRef {
        url: "https://primary.example:3030".into(),
        dataset: "ds".into(),
    }
}

/// Export commit `seq` from `primary` as a `ReplicationEnvelope`, chained from `parent_hash`.
fn build_envelope_from_primary(
    primary: &Store,
    seq: u64,
    parent_hash: [u8; 32],
) -> ReplicationEnvelope {
    let info = primary.commit(seq).expect("commit exists");
    let ann = primary.annotation(seq);
    let diff = primary
        .diff(
            &At::Commit(seq - 1),
            &At::Commit(seq),
            &DiffOptions::default(),
        )
        .expect("diff available");
    let changes: Vec<(DiffOp, Quad)> = diff.iter().collect();
    let rc = ReplicatedCommit {
        commit: info,
        next_bnode: primary.commit_next_bnode(seq).unwrap(),
        message: ann.as_ref().and_then(|a| a.message.clone()),
        digest: ann.as_ref().and_then(|a| a.digest),
        changes,
    };
    ReplicationEnvelope::data_commit(primary.origin_dataset_id(seq), seq, parent_hash, rc)
}

#[test]
fn replication_json_unknown_format_refused_before_mutation() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("db");
    {
        let s = Store::open(&db, StoreOptions::default()).unwrap();
        insert_quad(&s, &quad("s1", "p", "v1"), None);
    }

    let rep_path = db.join("replication.json");
    let future_json = r#"{"format": 99, "role": "primary"}"#;
    std::fs::write(&rep_path, future_json).unwrap();

    let err = match Store::open(&db, StoreOptions::default()) {
        Ok(_) => panic!("expected Unsupported error"),
        Err(e) => e,
    };
    assert!(
        matches!(err, Error::Unsupported(_)),
        "expected Unsupported for unknown replication.json format, got {err:?}"
    );
    // File must remain untouched on disk.
    assert_eq!(std::fs::read_to_string(&rep_path).unwrap(), future_json);
}

#[test]
fn replication_envelope_unknown_format_and_tampered_hash_refused() {
    let dir = TempDir::new().unwrap();
    let primary = Store::open(&dir.path().join("primary"), StoreOptions::default()).unwrap();
    insert_quad(&primary, &quad("s1", "p", "v1"), None);
    let env = build_envelope_from_primary(&primary, 1, [0u8; 32]);

    // Roundtrip text & binary formats.
    for binary in [false, true] {
        let mut wire = Vec::new();
        {
            let mut pw = PatchWriter::new(&mut wire, binary);
            write_envelope(&mut pw, &env).unwrap();
        }
        let parsed = read_envelopes(&wire[..], binary, primary.dataset_id()).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].record_hash, env.record_hash);
        assert_eq!(parsed[0].commit_seq(), Some(1));
    }

    // Format 2 in text wire refused cleanly.
    let mut bad_text = Vec::new();
    {
        let mut pw = PatchWriter::new(&mut bad_text, false);
        write_envelope(&mut pw, &env).unwrap();
    }
    let bad_text_str = String::from_utf8(bad_text).unwrap().replace(
        &format!("H replicationFormat \"{REPLICATION_RECORD_FORMAT}\""),
        "H replicationFormat \"2\"",
    );
    assert!(
        bad_text_str.contains("H replicationFormat \"2\""),
        "expected replacement in text patch: {bad_text_str}"
    );
    let err = read_envelopes(bad_text_str.as_bytes(), false, primary.dataset_id()).unwrap_err();
    assert!(
        matches!(err, Error::Unsupported(_)),
        "expected Unsupported for envelope format 2, got {err:?}"
    );

    // Tampered recordHash detected immediately.
    let mut tampered = env.clone();
    tampered.record_hash[0] ^= 0xff;
    let err = tampered.verify().unwrap_err();
    assert!(
        matches!(err, Error::Diverged(_)),
        "expected Diverged for tampered recordHash, got {err:?}"
    );
}

#[test]
fn capture_manifest_validation_refuses_unknown_fields_and_unsafe_paths() {
    let ds_id = uuid::Uuid::new_v4();
    let valid = CaptureManifest {
        format: CAPTURE_MANIFEST_FORMAT,
        capture_kind: "single".into(),
        requires: Vec::new(),
        minimum_reader: sparkles_core::commit::OLDEST_DATASET_READER,
        id: "cap-1".into(),
        expires: "2030-01-01T00:00:00Z".into(),
        dataset: CaptureDatasetInfo {
            name: "ds".into(),
            id: ds_id,
            kind: "persistent".into(),
        },
        commit: CaptureCommitInfo {
            seq: 3,
            timestamp: "2030-01-01T00:00:00Z".into(),
            kind: "update".into(),
            inserted: 1,
            deleted: 0,
            quads: 10,
            bulk: false,
            exact: true,
            unvalidated: false,
        },
        generation: "gen-0001".into(),
        index_format: sparkles_core::formats::INDEX.writes,
        index_features: Vec::new(),
        piece_bytes: 1024 * 1024,
        cut_stream_pos: 3,
        cut_record_hash: None,
        files: vec![
            CaptureFileEntry {
                path: "CURRENT".into(),
                kind: "meta".into(),
                size: 16,
            },
            CaptureFileEntry {
                path: "dataset.json".into(),
                kind: "meta".into(),
                size: 128,
            },
            CaptureFileEntry {
                path: "commits.bin".into(),
                kind: "append".into(),
                size: 256,
            },
            CaptureFileEntry {
                path: "gen-0001/meta.json".into(),
                kind: "immutable".into(),
                size: 64,
            },
        ],
    };
    valid.validate().unwrap();
    assert_eq!(valid.total_bytes().unwrap(), 16 + 128 + 256 + 64);

    // Even a flat index without optional features needs a supported reader.
    let mut underdeclared = valid.clone();
    underdeclared.minimum_reader -= 1;
    assert!(matches!(underdeclared.validate(), Err(Error::Invalid(_))));

    // Unknown format version.
    let mut bad_fmt = valid.clone();
    bad_fmt.format = 2;
    assert!(matches!(bad_fmt.validate(), Err(Error::Unsupported(_))));

    // Unknown captureKind.
    let mut bad_kind = valid.clone();
    bad_kind.capture_kind = "family".into();
    assert!(matches!(bad_kind.validate(), Err(Error::Unsupported(_))));

    // Unknown required feature.
    let mut bad_feat = valid.clone();
    bad_feat.requires = vec!["encrypted-capture".into()];
    assert!(matches!(bad_feat.validate(), Err(Error::Unsupported(_))));

    // Path traversal.
    let mut bad_path = valid.clone();
    bad_path.files[0].path = "../escape".into();
    assert!(bad_path.validate().is_err());

    // Absolute path.
    let mut abs_path = valid.clone();
    abs_path.files[0].path = "/etc/passwd".into();
    assert!(abs_path.validate().is_err());

    // Invalid capture ID (path traversal / slash).
    let mut bad_id = valid.clone();
    bad_id.id = "../bad".into();
    assert!(bad_id.validate().is_err());

    // Invalid generation name.
    let mut bad_gen = valid.clone();
    bad_gen.generation = "../evil".into();
    assert!(bad_gen.validate().is_err());

    // cutStreamPos != commit.seq.
    let mut bad_cut = valid.clone();
    bad_cut.cut_stream_pos = 99;
    assert!(bad_cut.validate().is_err());

    // Duplicate file entries.
    let mut dup = valid.clone();
    dup.files.push(valid.files[0].clone());
    assert!(dup.validate().is_err());

    // Unknown file kind.
    let mut bad_file_kind = valid.clone();
    bad_file_kind.files[0].kind = "symlink".into();
    assert!(bad_file_kind.validate().is_err());

    // Missing required core file (`CURRENT`).
    let mut missing_current = valid.clone();
    missing_current.files.remove(0);
    assert!(missing_current.validate().is_err());

    // Total bytes overflow.
    let mut overflow = valid.clone();
    overflow.files[0].size = u64::MAX;
    overflow.files[1].size = 1;
    assert!(overflow.validate().is_err());
    assert!(overflow.total_bytes().is_err());
}

#[test]
fn role_persistence_and_write_fencing() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("db");

    {
        let s = Store::open(&db, StoreOptions::default()).unwrap();
        assert_eq!(s.role(), Role::Primary);
        insert_quad(&s, &quad("s1", "p", "v1"), None);

        // Switch to Replica and verify write fencing on all mutation APIs.
        s.set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();
        assert!(s.role().is_replica());

        assert!(matches!(
            s.try_write_with(CommitKind::Update, WriteOptions::default()),
            Err(Error::ReadReplica { .. })
        ));
        assert!(matches!(
            s.set_prefix("ex", "http://example.org/"),
            Err(Error::ReadReplica { .. })
        ));
        let patch = b"TX .\nA <http://example.org/s2> <http://example.org/p> \"v2\" .\nTC .\n";
        assert!(matches!(
            s.apply_patch(&patch[..], &PatchOptions::default()),
            Err(Error::ReadReplica { .. })
        ));
        assert!(matches!(
            s.load(&[Source::from_bytes(
                b"<http://example.org/s2> <http://example.org/p> \"v2\" .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )]),
            Err(Error::ReadReplica { .. })
        ));

        // Reads, snapshots, compaction, and replication capture must still succeed on a replica.
        assert_eq!(s.snapshot().len(), 1);
        s.compact().unwrap();
        let cap = s.replication_capture("cap-r1").unwrap();
        assert_eq!(cap.commit.seq, 1);
        drop(cap);
    }

    // Reopen persists Replica role.
    {
        let s = Store::open(&db, StoreOptions::default()).unwrap();
        assert_eq!(
            s.role(),
            Role::Replica {
                primary: primary_ref()
            }
        );
        assert!(matches!(
            s.try_write_with(CommitKind::Update, WriteOptions::default()),
            Err(Error::ReadReplica { .. })
        ));

        // Demoted also refuses writes with Error::Demoted.
        s.set_role(Role::Demoted).unwrap();
        assert_eq!(s.role(), Role::Demoted);
        assert!(matches!(
            s.try_write_with(CommitKind::Update, WriteOptions::default()),
            Err(Error::Demoted)
        ));
    }

    // Reopen persists Demoted role.
    {
        let s = Store::open(&db, StoreOptions::default()).unwrap();
        assert_eq!(s.role(), Role::Demoted);
        assert!(matches!(
            s.try_write_with(CommitKind::Update, WriteOptions::default()),
            Err(Error::Demoted)
        ));
    }
}

#[test]
fn apply_replicated_preserves_identity_bnodes_triple_terms_and_f06_digests() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");

    let opts = StoreOptions {
        commit_digests: true,
        ..StoreOptions::default()
    };
    let primary = Store::open(&p_dir, opts.clone()).unwrap();
    materialize_capture(&primary, &r_dir);
    let replica = Store::open(&r_dir, opts).unwrap();
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();

    // Commit 1: blank node + RDF 1.2 triple term with blank node + annotation message.
    {
        let wopts = WriteOptions {
            message: Some(Arc::from("first commit with bnodes")),
            ..WriteOptions::default()
        };
        let mut w = primary.try_write_with(CommitKind::Update, wopts).unwrap();
        let bn_id = w.new_bnode();
        let bn_label = sparkles_core::id::bnode_label(bn_id.payload());
        let bn = BlankNode::new_unchecked(bn_label);
        let tt = Triple::new(
            NamedOrBlankNode::BlankNode(bn),
            ex("inner"),
            Term::Literal(Literal::new_simple_literal("nested")),
        );
        let p_id = w.intern(&ex("p").into()).unwrap();
        let hello_id = w
            .intern(&Term::Literal(Literal::new_simple_literal("hello")))
            .unwrap();
        let holder_id = w.intern(&ex("holder").into()).unwrap();
        let about_id = w.intern(&ex("about").into()).unwrap();
        let tt_id = w.intern(&Term::Triple(Box::new(tt))).unwrap();
        let g1_id = w.intern(&ex("g1").into()).unwrap();

        w.insert([bn_id, p_id, hello_id, sparkles_core::id::Id::DEFAULT_GRAPH])
            .unwrap();
        w.insert([holder_id, about_id, tt_id, g1_id]).unwrap();
        w.commit().unwrap();
    }

    // Commit 2: delete one quad and insert another.
    {
        let diff1 = primary
            .diff(&At::Commit(0), &At::Commit(1), &DiffOptions::default())
            .unwrap();
        let first_q = diff1.iter().next().unwrap().1;
        let wopts = WriteOptions {
            message: Some(Arc::from("second commit")),
            ..WriteOptions::default()
        };
        let mut w = primary.try_write_with(CommitKind::Update, wopts).unwrap();
        let q_del = [
            w.intern(&first_q.subject.into()).unwrap(),
            w.intern(&first_q.predicate.into()).unwrap(),
            w.intern(&first_q.object).unwrap(),
            match first_q.graph_name {
                GraphName::DefaultGraph => sparkles_core::id::Id::DEFAULT_GRAPH,
                GraphName::NamedNode(n) => w.intern(&n.into()).unwrap(),
                GraphName::BlankNode(b) => w.intern(&b.into()).unwrap(),
            },
        ];
        w.delete(q_del).unwrap();
        let q2 = quad_in("g2", "s2", "p", "v2");
        let q_add = [
            w.intern(&q2.subject.into()).unwrap(),
            w.intern(&q2.predicate.into()).unwrap(),
            w.intern(&q2.object).unwrap(),
            match q2.graph_name {
                GraphName::NamedNode(n) => w.intern(&n.into()).unwrap(),
                _ => unreachable!(),
            },
        ];
        w.insert(q_add).unwrap();
        w.commit().unwrap();
    }

    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);
    let env2 = build_envelope_from_primary(&primary, 2, env1.record_hash);

    let head = replica
        .apply_replicated_envelopes(&[env1.clone(), env2.clone()])
        .unwrap();
    assert_eq!(head, 2);

    // Quads, blank node ids, commit metadata, annotations, F06 digests, and next_bnode must match.
    assert_eq!(dump_quads(&primary), dump_quads(&replica));
    assert_eq!(replica.head_commit().seq, primary.head_commit().seq);
    assert_eq!(
        replica.head_commit().timestamp_ms,
        primary.head_commit().timestamp_ms
    );
    assert_eq!(replica.head_commit().kind, primary.head_commit().kind);
    assert_eq!(replica.head_commit().quads, primary.head_commit().quads);
    assert_eq!(replica.next_bnode_counter(), primary.next_bnode_counter());
    assert_eq!(replica.annotation(1), primary.annotation(1));
    assert_eq!(replica.annotation(2), primary.annotation(2));

    // Reopen replica and verify persistence of quads, head, next_bnode, and recordHash chain.
    drop(replica);
    let reopened = Store::open(&r_dir, StoreOptions::default()).unwrap();
    assert_eq!(dump_quads(&primary), dump_quads(&reopened));
    assert_eq!(reopened.head_commit().seq, 2);
    assert_eq!(
        reopened.replication_file().last_hash_bytes().unwrap(),
        Some(env2.record_hash)
    );
    assert_eq!(reopened.replication_file().applied_stream_pos, 2);

    // Idempotent duplicate replay with identical hash succeeds without changing head.
    assert_eq!(
        reopened
            .apply_replicated_envelopes(&[env1, env2.clone()])
            .unwrap(),
        2
    );

    // Duplicate replay with a differing hash at the already-applied head is flagged as Diverged.
    let mut bad_dup = env2;
    bad_dup.parent_record_hash = [9u8; 32];
    bad_dup.record_hash = compute_envelope_hash(
        bad_dup.format,
        bad_dup.dataset_id,
        bad_dup.branch_id,
        bad_dup.stream_pos,
        bad_dup.parent_record_hash,
        &bad_dup.variant,
    );
    assert!(matches!(
        reopened.apply_replicated_envelopes(&[bad_dup]),
        Err(Error::Diverged(_))
    ));
}

#[test]
fn apply_replicated_strict_net_change_and_count_checks_detect_divergence() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");

    let primary = Store::open(&p_dir, StoreOptions::default()).unwrap();
    insert_quad(&primary, &quad("s1", "p", "v1"), None);
    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);
    let replica = clone_via_capture(&primary, &r_dir);
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();

    // Missing anchor at head > 0 must be refused (no zero-parent bypass; P1-7).
    let mut no_anchor_info = primary.head_commit();
    no_anchor_info.seq = 2;
    no_anchor_info.quads = 2;
    no_anchor_info.inserted = 1;
    no_anchor_info.deleted = 0;
    let no_anchor_env = ReplicationEnvelope::data_commit(
        primary.dataset_id(),
        2,
        [0u8; 32],
        ReplicatedCommit {
            commit: no_anchor_info,
            next_bnode: primary.next_bnode_counter(),
            message: None,
            digest: None,
            changes: vec![(DiffOp::Add, quad("s_unanchored", "p", "v"))],
        },
    );
    assert!(matches!(
        replica.apply_replicated_envelopes(&[no_anchor_env]),
        Err(Error::Conflict(_))
    ));

    // Anchor commit 1's canonical recordHash just as a real capture cut does.
    drop(replica);
    {
        let mut rep = read_replication_file(&r_dir).unwrap().unwrap();
        rep.applied_stream_pos = 1;
        rep.note_record_hash(1, env1.record_hash);
        write_replication_file(&r_dir, &rep).unwrap();
    }
    let replica = Store::open(&r_dir, StoreOptions::default()).unwrap();

    // 1. Adding a quad that is already present must fail with Diverged.
    let mut bad_add_info = primary.head_commit();
    bad_add_info.seq = 2;
    bad_add_info.quads = 2;
    bad_add_info.inserted = 1;
    bad_add_info.deleted = 0;
    let bad_add = ReplicatedCommit {
        commit: bad_add_info,
        next_bnode: primary.next_bnode_counter(),
        message: None,
        digest: None,
        changes: vec![(DiffOp::Add, quad("s1", "p", "v1"))],
    };
    let env_bad_add =
        ReplicationEnvelope::data_commit(primary.dataset_id(), 2, env1.record_hash, bad_add);
    assert!(matches!(
        replica.apply_replicated_envelopes(&[env_bad_add]),
        Err(Error::Diverged(_))
    ));
    assert_eq!(replica.head_commit().seq, 1);

    // 2. Deleting a quad that is absent must fail with Diverged.
    let mut bad_del_info = primary.head_commit();
    bad_del_info.seq = 2;
    bad_del_info.quads = 0;
    bad_del_info.inserted = 0;
    bad_del_info.deleted = 1;
    let bad_del = ReplicatedCommit {
        commit: bad_del_info,
        next_bnode: primary.next_bnode_counter(),
        message: None,
        digest: None,
        changes: vec![(DiffOp::Remove, quad("missing", "p", "v"))],
    };
    let env_bad_del =
        ReplicationEnvelope::data_commit(primary.dataset_id(), 2, env1.record_hash, bad_del);
    assert!(matches!(
        replica.apply_replicated_envelopes(&[env_bad_del]),
        Err(Error::Diverged(_))
    ));
    assert_eq!(replica.head_commit().seq, 1);

    // 3. Quad count mismatch must fail with Diverged.
    let mut bad_count_info = primary.head_commit();
    bad_count_info.seq = 2;
    bad_count_info.quads = 99;
    bad_count_info.inserted = 1;
    bad_count_info.deleted = 0;
    let bad_count = ReplicatedCommit {
        commit: bad_count_info,
        next_bnode: primary.next_bnode_counter(),
        message: None,
        digest: None,
        changes: vec![(DiffOp::Add, quad("s2", "p", "v2"))],
    };
    let env_bad_count =
        ReplicationEnvelope::data_commit(primary.dataset_id(), 2, env1.record_hash, bad_count);
    assert!(matches!(
        replica.apply_replicated_envelopes(&[env_bad_count]),
        Err(Error::Diverged(_))
    ));
    assert_eq!(replica.head_commit().seq, 1);

    // 4. Zero parentRecordHash when head > 0 must be rejected as Diverged (P1-7).
    insert_quad(&primary, &quad("s2", "p", "v2"), None);
    let env2_zero_parent = build_envelope_from_primary(&primary, 2, [0u8; 32]);
    assert!(matches!(
        replica.apply_replicated_envelopes(&[env2_zero_parent]),
        Err(Error::Diverged(_))
    ));
    assert_eq!(replica.head_commit().seq, 1);

    // 5. Properly chained commit 2 succeeds; broken chain on commit 3 fails with Diverged.
    let env2 = build_envelope_from_primary(&primary, 2, env1.record_hash);
    replica.apply_replicated_envelopes(&[env2]).unwrap();
    assert_eq!(replica.head_commit().seq, 2);

    insert_quad(&primary, &quad("s3", "p", "v3"), None);
    let env3_bad_chain = build_envelope_from_primary(&primary, 3, [7u8; 32]);
    assert!(matches!(
        replica.apply_replicated_envelopes(&[env3_bad_chain]),
        Err(Error::Diverged(_))
    ));
    assert_eq!(replica.head_commit().seq, 2);
}

#[test]
fn adopt_generation_online_catchup_and_monotonic_reads() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");
    let stage_dir = dir.path().join("stage");

    let primary = Store::open(&p_dir, StoreOptions::default()).unwrap();
    insert_quad(&primary, &quad("s1", "p", "v1"), None);

    let replica = clone_via_capture(&primary, &r_dir);
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();

    // Hold a concurrent snapshot on the replica before online generation adoption.
    let old_snap = replica.snapshot();
    assert_eq!(old_snap.commit, 1);
    assert_eq!(old_snap.len(), 1);

    // Advance primary across a load + compaction + normal commit.
    primary
        .load(&[Source::from_bytes(
            b"<http://example.org/b1> <http://example.org/p> \"bulk1\" .\n\
              <http://example.org/b2> <http://example.org/p> \"bulk2\" .\n"
                .to_vec(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    primary.compact().unwrap();
    insert_quad(&primary, &quad("s3", "p", "v3"), None);
    assert_eq!(primary.head_commit().seq, 3);
    assert_eq!(primary.head_commit().quads, 4);

    // Stage a capture of primary into `stage_dir`.
    materialize_capture(&primary, &stage_dir);

    // Adopt the staged generation online on the replica.
    let adopted = replica.adopt_generation(&stage_dir).unwrap();
    assert_eq!(adopted.seq, 3);
    assert_eq!(adopted.quads, 4);

    // Old reader still sees commit 1 cleanly while new readers see commit 3.
    assert_eq!(old_snap.commit, 1);
    assert_eq!(old_snap.len(), 1);
    drop(old_snap);

    assert_eq!(replica.head_commit().seq, 3);
    assert_eq!(dump_quads(&primary), dump_quads(&replica));

    // Reopen replica to verify adopted generation survives restart cleanly.
    drop(replica);
    let reopened = Store::open(&r_dir, StoreOptions::default()).unwrap();
    assert_eq!(reopened.head_commit().seq, 3);
    assert_eq!(dump_quads(&primary), dump_quads(&reopened));
}

#[test]
fn promote_crash_recovery_and_lineage_adoption() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r1_dir = dir.path().join("replica1");
    let r2_dir = dir.path().join("replica2");

    let primary = Store::open(&p_dir, StoreOptions::default()).unwrap();
    let orig_id = primary.dataset_id();
    insert_quad(&primary, &quad("s1", "p", "v1"), None);
    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);

    let r1 = clone_via_capture(&primary, &r1_dir);
    r1.set_role(Role::Replica {
        primary: primary_ref(),
    })
    .unwrap();
    drop(r1);
    {
        let mut rep = read_replication_file(&r1_dir).unwrap().unwrap();
        rep.applied_stream_pos = 1;
        rep.note_record_hash(1, env1.record_hash);
        write_replication_file(&r1_dir, &rep).unwrap();
    }
    let r1 = Store::open(&r1_dir, StoreOptions::default()).unwrap();

    let r2 = clone_via_capture(&primary, &r2_dir);
    r2.set_role(Role::Replica {
        primary: primary_ref(),
    })
    .unwrap();
    drop(r2);
    {
        let mut rep = read_replication_file(&r2_dir).unwrap().unwrap();
        rep.applied_stream_pos = 1;
        rep.note_record_hash(1, env1.record_hash);
        write_replication_file(&r2_dir, &rep).unwrap();
    }
    let r2 = Store::open(&r2_dir, StoreOptions::default()).unwrap();

    // Simulate a crash mid-promotion on r1: `promoting` marker written to replication.json,
    // no identity files rewritten yet.
    let crash_new_id = uuid::Uuid::new_v4();
    {
        let mut rep = read_replication_file(&r1_dir).unwrap().unwrap();
        rep.promoting = Some(PendingPromotion {
            new_id: crash_new_id,
            old_id: orig_id,
            fork_seq: 1,
            promoted_ms: 1_700_000_000_000,
        });
        write_replication_file(&r1_dir, &rep).unwrap();
    }
    drop(r1);

    // Reopen r1: startup recovery completes the promotion idempotently.
    let r1 = Store::open(&r1_dir, StoreOptions::default()).unwrap();
    assert_eq!(r1.role(), Role::Primary);
    assert_eq!(r1.dataset_id(), crash_new_id);
    let ds_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(r1_dir.join("dataset.json")).unwrap()).unwrap();
    assert_eq!(ds_json["id"], crash_new_id.to_string());
    assert!(r1.replication_file().promoting.is_none());
    assert_eq!(
        r1.lineage(),
        vec![LineageEntry {
            id: orig_id,
            end: 1,
            promoted_ms: 1_700_000_000_000,
        }]
    );

    // Promoted r1 accepts writes and accepts RDF Patch with `H prev` naming old lineage id.
    {
        let patch_commit = format!(
            "H prev <urn:sparkles:commit:{orig_id}:1> .\nTX .\nA <http://example.org/s2> <http://example.org/p> \"v2\" .\nTC .\n"
        );
        let outcome = r1
            .apply_patch(patch_commit.as_bytes(), &PatchOptions::default())
            .unwrap();
        assert_eq!(outcome.receipt.commit.seq, 2);
    }

    // r2 adopts r1's new lineage cleanly since r2.head_commit().seq (1) <= fork_seq (1).
    r2.adopt_lineage(r1.dataset_id(), &r1.lineage()).unwrap();
    assert_eq!(r2.dataset_id(), r1.dataset_id());
    assert_eq!(r2.lineage(), r1.lineage());
    assert_eq!(
        check_lineage(r2.dataset_id(), &r2.lineage(), orig_id, 1),
        LineageCheck::AncestorCovered(r1.lineage()[0])
    );

    // Now r2 can apply r1's post-promotion commit 2 chained from env1's canonical hash!
    let env2 = build_envelope_from_primary(&r1, 2, env1.record_hash);
    assert_eq!(r2.apply_replicated_envelopes(&[env2]).unwrap(), 2);
    assert_eq!(r2.head_commit().seq, 2);
    assert_eq!(dump_quads(&r1), dump_quads(&r2));

    // Direct live `promote()` on r2 works without restart too.
    let (r2_promoted_id, entry) = r2.promote().unwrap();
    assert_ne!(r2_promoted_id, r1.dataset_id());
    assert_eq!(entry.id, r1.dataset_id());
    assert_eq!(entry.end, 2);
    assert_eq!(r2.role(), Role::Primary);
    assert_eq!(r2.lineage().len(), 2);
    insert_quad(&r2, &quad("s3", "p", "v3"), None);
    assert_eq!(r2.head_commit().seq, 3);
}

#[test]
fn replica_holds_and_capture_leases_respect_pins_and_bounds() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("db");

    let opts = StoreOptions {
        history_max_generations: 3,
        ..StoreOptions::default()
    };
    let s = Store::open(&db, opts).unwrap();

    for i in 1..=5 {
        insert_quad(&s, &quad(&format!("s{i}"), "p", "v"), None);
        s.compact().unwrap();
    }

    // Record a follower at commit 2 with a 1-hour hold TTL.
    s.record_follower("replica-a", 2, 2, None, None, 3_600_000)
        .unwrap();
    let rep = s.replication_file();
    assert_eq!(rep.format, REPLICATION_FORMAT);
    assert_eq!(rep.followers.get("replica-a").map(|f| f.applied), Some(2));

    // Capture holds a Capture lease and releases it on drop.
    let cap = s.replication_capture("cap-hold-test").unwrap();
    let holds_during: Vec<String> = s
        .history()
        .generations
        .iter()
        .flat_map(|g| g.held_by.iter().map(ToString::to_string))
        .collect();
    assert!(
        holds_during.iter().any(|h| h == "capture:cap-hold-test"),
        "expected capture:cap-hold-test hold, got {holds_during:?}"
    );
    drop(cap);
    let holds_after: Vec<String> = s
        .history()
        .generations
        .iter()
        .flat_map(|g| g.held_by.iter().map(ToString::to_string))
        .collect();
    assert!(
        !holds_after.iter().any(|h| h == "capture:cap-hold-test"),
        "capture hold should be released on drop"
    );

    // Expiring the follower hold (TTL = 0) clears the replica hold cleanly.
    s.record_follower("replica-a", 2, 2, None, None, 0).unwrap();
    let holds_final: Vec<String> = s
        .history()
        .generations
        .iter()
        .flat_map(|g| g.held_by.iter().map(ToString::to_string))
        .collect();
    assert!(
        !holds_final.iter().any(|h| h == "replica:replica-a"),
        "replica hold should clear when ttl is 0"
    );
}

#[test]
fn strict_wire_grammar_rejects_malformed_envelopes() {
    let dir = TempDir::new().unwrap();
    let primary = Store::open(&dir.path().join("primary"), StoreOptions::default()).unwrap();
    insert_quad(&primary, &quad("s1", "p", "v1"), None);
    let env = build_envelope_from_primary(&primary, 1, [0u8; 32]);

    let mut text_wire = Vec::new();
    {
        let mut pw = PatchWriter::new(&mut text_wire, false);
        write_envelope(&mut pw, &env).unwrap();
    }
    let valid_text = String::from_utf8(text_wire).unwrap();

    // 1. Duplicate header rejected.
    let dup_hdr = format!("H streamPos \"1\" .\n{valid_text}");
    assert!(read_envelopes(dup_hdr.as_bytes(), false, primary.dataset_id()).is_err());

    // 2. Missing required header (`recordHash`) rejected.
    let missing_hash: String = valid_text
        .lines()
        .filter(|l| !l.starts_with("H recordHash "))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert!(read_envelopes(missing_hash.as_bytes(), false, primary.dataset_id()).is_err());

    // 3. Missing required header (`replicationFormat`) rejected.
    let missing_fmt: String = valid_text
        .lines()
        .filter(|l| !l.starts_with("H replicationFormat "))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert!(read_envelopes(missing_fmt.as_bytes(), false, primary.dataset_id()).is_err());

    // 4. `A` outside `TX` rejected.
    let a_outside_tx = valid_text.replace("TX .\n", "");
    assert!(read_envelopes(a_outside_tx.as_bytes(), false, primary.dataset_id()).is_err());

    // 5. `PA` prefix row rejected inside replication stream.
    let with_prefix = valid_text.replace("TX .\n", "PA \"ex\" <http://example.org/> .\nTX .\n");
    assert!(read_envelopes(with_prefix.as_bytes(), false, primary.dataset_id()).is_err());

    // 6. Trailing unclosed header block at EOF rejected.
    let trailing_hdr = format!("{valid_text}H replicationFormat \"1\" .\n");
    assert!(read_envelopes(trailing_hdr.as_bytes(), false, primary.dataset_id()).is_err());

    // 7. `transfer=copy` without `bulk=true` is rejected, and `TX`/`A`/`TC` on a valid
    // BulkCopy envelope is rejected.
    let non_bulk_copy = ReplicationEnvelope::bulk_copy(
        primary.dataset_id(),
        1,
        [0u8; 32],
        primary.commit(1).unwrap(),
        primary.commit_next_bnode(1).unwrap(),
        None,
        None,
    );
    let mut non_bulk_wire = Vec::new();
    {
        let mut pw = PatchWriter::new(&mut non_bulk_wire, false);
        write_envelope(&mut pw, &non_bulk_copy).unwrap();
    }
    assert!(read_envelopes(&non_bulk_wire[..], false, primary.dataset_id()).is_err());

    let mut bulk_info = primary.commit(1).unwrap();
    bulk_info.bulk = true;
    let bulk_env = ReplicationEnvelope::bulk_copy(
        primary.dataset_id(),
        1,
        [0u8; 32],
        bulk_info,
        primary.commit_next_bnode(1).unwrap(),
        None,
        None,
    );
    let mut bulk_wire = Vec::new();
    {
        let mut pw = PatchWriter::new(&mut bulk_wire, false);
        write_envelope(&mut pw, &bulk_env).unwrap();
    }
    let bulk_text = String::from_utf8(bulk_wire).unwrap();
    assert_eq!(
        read_envelopes(bulk_text.as_bytes(), false, primary.dataset_id())
            .unwrap()
            .len(),
        1
    );
    let bad_bulk = bulk_text.replace(
        "Z .\n",
        "TX .\nA <http://example.org/x> <http://example.org/p> \"v\" .\nTC .\n",
    );
    assert!(read_envelopes(bad_bulk.as_bytes(), false, primary.dataset_id()).is_err());

    // 8. Mismatched `H prev` sequence rejected.
    let bad_prev = valid_text.replace(":0>", ":99>");
    assert_ne!(bad_prev, valid_text);
    assert!(read_envelopes(bad_prev.as_bytes(), false, primary.dataset_id()).is_err());

    // 9. Mismatched `H prev` dataset UUID with matching sequence rejected (P2-4).
    let wrong_ds = uuid::Uuid::new_v4();
    let orig_prev = format!("<urn:uuid:{}#commit:0>", primary.dataset_id());
    let forged_prev = format!("<urn:uuid:{wrong_ds}#commit:0>");
    let bad_prev_ds = valid_text.replace(&orig_prev, &forged_prev);
    assert_ne!(bad_prev_ds, valid_text);
    assert!(
        read_envelopes(bad_prev_ds.as_bytes(), false, primary.dataset_id()).is_err(),
        "H prev with a foreign dataset UUID must be rejected"
    );
}

#[test]
fn pending_batch_crash_recovery_reconciles_cursor_annotations_and_digests() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");
    let opts = StoreOptions {
        commit_digests: true,
        ..StoreOptions::default()
    };

    let primary = Store::open(&p_dir, opts.clone()).unwrap();
    materialize_capture(&primary, &r_dir);
    let replica = Store::open(&r_dir, opts.clone()).unwrap();
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();

    insert_quad(&primary, &quad("s1", "p", "v1"), Some("c1"));
    insert_quad(&primary, &quad("s2", "p", "v2"), Some("c2"));
    insert_quad(&primary, &quad("s3", "p", "v3"), Some("c3"));

    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);
    let env2 = build_envelope_from_primary(&primary, 2, env1.record_hash);
    let env3 = build_envelope_from_primary(&primary, 3, env2.record_hash);

    // Apply commits 1 and 2 normally.
    assert_eq!(
        replica
            .apply_replicated_envelopes(&[env1.clone(), env2.clone()])
            .unwrap(),
        2
    );
    drop(replica);

    // Simulate crash AFTER WAL committed commit 2, BEFORE replication.json cursor updated:
    // rewind replication.json cursor back to 1 while leaving pending_batch for commit 2 (and
    // an uncommitted commit 3 entry that never reached WAL).
    let mut rep = read_replication_file(&r_dir).unwrap().unwrap();
    rep.applied_stream_pos = 1;
    rep.last_record_hash = Some(hex_encode(&env1.record_hash));
    rep.record_hashes.remove(&2);
    rep.pending_batch = Some(PendingBatch {
        base_seq: 1,
        entries: vec![
            PendingBatchEntry {
                seq: 2,
                stream_pos: 2,
                record_hash: hex_encode(&env2.record_hash),
                message: Some("c2".into()),
                digest: primary
                    .annotation(2)
                    .and_then(|a| a.digest)
                    .map(|d| hex_encode(&d)),
                commit_meta: None,
            },
            PendingBatchEntry {
                seq: 3,
                stream_pos: 3,
                record_hash: hex_encode(&env3.record_hash),
                message: Some("c3".into()),
                digest: primary
                    .annotation(3)
                    .and_then(|a| a.digest)
                    .map(|d| hex_encode(&d)),
                commit_meta: None,
            },
        ],
        settings_entries: Vec::new(),
    });
    write_replication_file(&r_dir, &rep).unwrap();

    // Reopen: recovery reconciles replication.json to committed head 2, ignores uncommitted 3,
    // and clears pending_batch.
    let recovered = Store::open(&r_dir, opts).unwrap();
    assert_eq!(recovered.head_commit().seq, 2);
    let rec_rep = recovered.replication_file();
    assert!(rec_rep.pending_batch.is_none());
    assert_eq!(rec_rep.applied_stream_pos, 2);
    assert_eq!(rec_rep.last_hash_bytes().unwrap(), Some(env2.record_hash));
    assert_eq!(recovered.annotation(2), primary.annotation(2));
    assert!(recovered.annotation(3).is_none());

    // Subsequent commit 3 applies cleanly with unbroken digest and recordHash chain.
    assert_eq!(recovered.apply_replicated_envelopes(&[env3]).unwrap(), 3);
    assert_eq!(recovered.annotation(3), primary.annotation(3));
    assert_eq!(dump_quads(&recovered), dump_quads(&primary));
}

#[test]
fn duplicate_without_retained_hash_evidence_is_refused() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");

    let primary = Store::open(&p_dir, StoreOptions::default()).unwrap();
    materialize_capture(&primary, &r_dir);
    let replica = Store::open(&r_dir, StoreOptions::default()).unwrap();
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();

    insert_quad(&primary, &quad("s1", "p", "v1"), None);
    insert_quad(&primary, &quad("s2", "p", "v2"), None);
    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);
    let env2 = build_envelope_from_primary(&primary, 2, env1.record_hash);
    replica
        .apply_replicated_envelopes(&[env1.clone(), env2])
        .unwrap();
    drop(replica);

    // Evict hash for commit 1 from replication.json (simulating expired window).
    let mut rep = read_replication_file(&r_dir).unwrap().unwrap();
    rep.record_hashes.remove(&1);
    write_replication_file(&r_dir, &rep).unwrap();

    let reopened = Store::open(&r_dir, StoreOptions::default()).unwrap();
    assert!(matches!(
        reopened.apply_replicated_envelopes(&[env1]),
        Err(Error::Conflict(_))
    ));
}

#[test]
fn lineage_adoption_crash_recovery_completes_idempotently() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");

    let primary = Store::open(&p_dir, StoreOptions::default()).unwrap();
    let orig_id = primary.dataset_id();
    insert_quad(&primary, &quad("s1", "p", "v1"), None);
    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);

    let replica = clone_via_capture(&primary, &r_dir);
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();
    replica
        .note_canonical_record_hash(1, env1.record_hash, true)
        .unwrap();
    drop(replica);

    // Simulate crash after writing adopting_lineage intent before reidentifying files.
    let new_id = uuid::Uuid::new_v4();
    let new_lineage = vec![LineageEntry {
        id: orig_id,
        end: 1,
        promoted_ms: 1_700_000_000_000,
    }];
    let mut rep = read_replication_file(&r_dir).unwrap().unwrap();
    rep.adopting_lineage = Some(PendingLineageAdoption {
        new_id,
        old_id: orig_id,
        head_seq: 1,
        lineage: new_lineage.clone(),
    });
    write_replication_file(&r_dir, &rep).unwrap();

    let recovered = Store::open(&r_dir, StoreOptions::default()).unwrap();
    assert_eq!(recovered.dataset_id(), new_id);
    assert_eq!(recovered.lineage(), new_lineage);
    assert_eq!(recovered.origin_dataset_id(1), orig_id);
    assert_eq!(recovered.origin_dataset_id(2), new_id);
    assert!(recovered.replication_file().adopting_lineage.is_none());
}

#[test]
fn adopt_generation_preserves_flags_repairs_same_head_and_recovers_pending_cut() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");
    let stage_dir = dir.path().join("stage");

    let primary = Store::open(
        &p_dir,
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
    )
    .unwrap();
    // Commit 1: bulk load (bulk = true).
    primary
        .load(&[Source::from_bytes(
            b"<http://example.org/b1> <http://example.org/p> \"bulk\" .\n".to_vec(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    assert!(primary.commit(1).unwrap().bulk);

    let replica = clone_via_capture(&primary, &r_dir);
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();

    // Same-head adoption repairs missing cut_record_hash cleanly (P1-5).
    let cut1 = [0x11u8; 32];
    materialize_capture(&primary, &stage_dir);
    let same = replica
        .adopt_generation_with_cut(&stage_dir, Some(1), Some(cut1))
        .unwrap();
    assert_eq!(same.seq, 1);
    assert_eq!(
        replica.replication_file().last_hash_bytes().unwrap(),
        Some(cut1)
    );
    std::fs::remove_dir_all(&stage_dir).unwrap();

    // Commit 2: named-graph-only write (default_graph = false).
    insert_quad(&primary, &quad_in("g1", "s2", "p", "v2"), None);
    let c2_primary = primary.commit(2).unwrap();
    assert!(!c2_primary.default_graph);
    materialize_capture(&primary, &stage_dir);

    let cut2 = [0x22u8; 32];
    let adopted = replica
        .adopt_generation_with_cut(&stage_dir, Some(2), Some(cut2))
        .unwrap();
    assert_eq!(adopted.seq, 2);
    // Catalog flags from staged capture must be preserved.
    assert!(replica.commit(1).unwrap().bulk);
    assert!(!replica.commit(2).unwrap().default_graph);
    assert_eq!(
        replica.replication_file().last_hash_bytes().unwrap(),
        Some(cut2)
    );
    drop(replica);

    // Simulate crash after CURRENT switched, with pending_adoption still set and stale cursor.
    let current_gen = std::fs::read_to_string(r_dir.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let mut rep = read_replication_file(&r_dir).unwrap().unwrap();
    rep.applied_stream_pos = 1;
    rep.last_record_hash = Some(hex_encode(&cut1));
    rep.pending_adoption = Some(PendingGenerationAdoption {
        target_generation: current_gen,
        head_seq: 2,
        cut_stream_pos: 2,
        cut_record_hash: Some(hex_encode(&cut2)),
        same_head: false,
        rollback_commits: None,
        rollback_annotations: None,
    });
    write_replication_file(&r_dir, &rep).unwrap();

    let recovered = Store::open(&r_dir, StoreOptions::default()).unwrap();
    let rec_rep = recovered.replication_file();
    assert!(rec_rep.pending_adoption.is_none());
    assert_eq!(rec_rep.applied_stream_pos, 2);
    assert_eq!(rec_rep.last_hash_bytes().unwrap(), Some(cut2));
}

#[test]
fn canonical_record_hash_and_commit_next_bnode_stable_across_writes_and_bulk_modes() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("primary");
    let opts = StoreOptions {
        bulk_threshold: 1,
        history_max_generations: 4,
        ..StoreOptions::default()
    };
    let primary = Store::open(&db, opts.clone()).unwrap();

    // Commit 1 allocates one blank node.
    {
        let mut w = primary
            .try_write_with(CommitKind::Update, WriteOptions::default())
            .unwrap();
        let bn = w.new_bnode();
        let p = w.intern(&ex("p").into()).unwrap();
        let o = w
            .intern(&Term::Literal(Literal::new_simple_literal("1")))
            .unwrap();
        w.insert([bn, p, o, sparkles_core::id::Id::DEFAULT_GRAPH])
            .unwrap();
        w.commit().unwrap();
    }
    let nb1_before = primary.commit_next_bnode(1).unwrap();
    let env1_before = build_envelope_from_primary(&primary, 1, [0u8; 32]);

    // Commit 2 allocates 10 more blank nodes.
    {
        let mut w = primary
            .try_write_with(CommitKind::Update, WriteOptions::default())
            .unwrap();
        let p = w.intern(&ex("p").into()).unwrap();
        for i in 0..10 {
            let bn = w.new_bnode();
            let o = w
                .intern(&Term::Literal(Literal::new_simple_literal(format!("b{i}"))))
                .unwrap();
            w.insert([bn, p, o, sparkles_core::id::Id::DEFAULT_GRAPH])
                .unwrap();
        }
        w.commit().unwrap();
    }

    // Historical commit 1's next_bnode and record_hash MUST NOT drift!
    assert_eq!(primary.commit_next_bnode(1).unwrap(), nb1_before);
    let env1_after = build_envelope_from_primary(&primary, 1, [0u8; 32]);
    assert_eq!(env1_after.record_hash, env1_before.record_hash);
    assert!(primary.commit_next_bnode(2).unwrap() > nb1_before);

    // Pin commit 1 with a follower hold so generation 1 survives the bulk rebuild in commit 3.
    primary
        .record_follower("keep-history", 1, 1, None, None, 3_600_000)
        .unwrap();

    // Commit 3 is a bulk load: BulkCopy and bulk=stream DataCommit MUST share record_hash!
    let env2 = build_envelope_from_primary(&primary, 2, env1_before.record_hash);
    primary
        .load(&[Source::from_bytes(
            b"<http://example.org/bk1> <http://example.org/p> \"bulk-val-1\" .\n\
              <http://example.org/bk2> <http://example.org/p> \"bulk-val-2\" .\n\
              <http://example.org/bk3> <http://example.org/p> \"bulk-val-3\" .\n\
              <http://example.org/bk4> <http://example.org/p> \"bulk-val-4\" .\n"
                .to_vec(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let info3 = primary.commit(3).unwrap();
    assert!(info3.bulk);
    let nb3 = primary.commit_next_bnode(3).unwrap();
    let env3_copy = ReplicationEnvelope::bulk_copy(
        primary.origin_dataset_id(3),
        3,
        env2.record_hash,
        info3,
        nb3,
        None,
        None,
    );
    let env3_stream = build_envelope_from_primary(&primary, 3, env2.record_hash);
    assert_eq!(env3_copy.record_hash, env3_stream.record_hash);
    assert!(env3_stream.payload_hash.is_some());

    // Roundtrip streamed bulk commit through wire and verify tampering changes fails payloadHash.
    let mut wire = Vec::new();
    {
        let mut pw = PatchWriter::new(&mut wire, false);
        write_envelope(&mut pw, &env3_stream).unwrap();
    }
    let decoded = read_envelopes(&wire[..], false, primary.dataset_id()).unwrap();
    assert_eq!(decoded[0].record_hash, env3_copy.record_hash);
    assert_eq!(decoded[0].payload_hash, env3_stream.payload_hash);

    // `record_hash` leaves the quads of a bulk commit out, so only `payloadHash` protects
    // them: a changed quad, a dropped quad and a changed hash are each refused by it.
    let payload_mismatch = |r: sparkles_core::Result<()>, what: &str| {
        let err = r.expect_err(what);
        assert!(
            matches!(&err, Error::Diverged(m) if m.contains("payloadHash mismatch")),
            "{what}: {err:?}"
        );
    };
    let EnvelopeVariant::DataCommit(streamed) = &env3_stream.variant else {
        panic!("a streamed bulk commit is a data commit");
    };
    let with_changes = |changes: Vec<(DiffOp, Quad)>| {
        let mut env = env3_stream.clone();
        env.variant = EnvelopeVariant::DataCommit(ReplicatedCommit {
            changes,
            ..streamed.clone()
        });
        env
    };
    let mut changed = streamed.changes.clone();
    changed[0].1.object = Term::Literal(Literal::new_simple_literal("tampered"));
    payload_mismatch(with_changes(changed).verify(), "changed quad");
    let mut dropped = streamed.changes.clone();
    dropped.pop().unwrap();
    payload_mismatch(with_changes(dropped).verify(), "dropped quad");

    let text = String::from_utf8(wire).unwrap();
    let read = |text: &str| read_envelopes(text.as_bytes(), false, primary.dataset_id()).map(drop);
    let hash = hex_encode(&env3_stream.payload_hash.unwrap());
    let quad_changed = text.replace("bulk-val-2", "bulk-val-X");
    assert_ne!(quad_changed, text);
    payload_mismatch(read(&quad_changed), "changed quad on the wire");
    let hash_changed = text.replace(&hash, &"00".repeat(32));
    assert_ne!(hash_changed, text);
    payload_mismatch(read(&hash_changed), "changed payloadHash on the wire");
    // without the header nothing would protect the quads, so its absence is refused
    let mut lines: Vec<&str> = text.lines().collect();
    let all = lines.len();
    lines.retain(|l| !l.starts_with("H payloadHash "));
    assert_eq!(lines.len(), all - 1, "{text}");
    let err = read(&format!("{}\n", lines.join("\n"))).unwrap_err();
    assert!(
        matches!(&err, Error::Corrupt(m) if m.contains("missing required payloadHash")),
        "{err:?}"
    );

    // Reopen preserves historical commit_next_bnode values.
    drop(primary);
    let reopened = Store::open(&db, opts).unwrap();
    assert_eq!(reopened.commit_next_bnode(1).unwrap(), nb1_before);
    assert_eq!(reopened.commit_next_bnode(3).unwrap(), nb3);
}

#[test]
fn follower_holds_restored_on_reopen_before_gc_and_bounded() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("db");

    let opts = StoreOptions {
        history_max_generations: 1,
        replication_hold_ttl_ms: 3_600_000,
        ..StoreOptions::default()
    };
    {
        let s = Store::open(&db, opts.clone()).unwrap();
        insert_quad(&s, &quad("s1", "p", "v1"), None);
        s.compact().unwrap();
        s.record_follower("replica-pin", 1, 1, None, None, 3_600_000)
            .unwrap();
        for i in 2..=4 {
            insert_quad(&s, &quad(&format!("s{i}"), "p", "v"), None);
            s.compact().unwrap();
        }
        assert!(
            s.diff(&At::Commit(0), &At::Commit(1), &DiffOptions::default())
                .is_ok(),
            "pinned commit 1 must survive compaction while follower hold is live"
        );
    }

    // Reopen: follower hold must be restored BEFORE collect_history runs in Store::open (P2-1).
    let reopened = Store::open(&db, opts).unwrap();
    assert!(
        reopened
            .diff(&At::Commit(0), &At::Commit(1), &DiffOptions::default())
            .is_ok(),
        "pinned commit 1 must NOT be GC'd on reopen before follower holds are restored"
    );

    // Follower table is bounded at MAX_FOLLOWER_RECORDS (128).
    for i in 0..150 {
        reopened
            .record_follower(&format!("f-{i}"), 4, 4, None, None, 3_600_000)
            .unwrap();
    }
    assert!(reopened.replication_file().followers.len() <= 128);

    // Expired follower holds are evicted from both replication.json and history holds.
    reopened
        .record_follower("ephemeral", 4, 4, None, None, 1)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(15));
    reopened.refresh_follower_holds(1);
    assert!(
        !reopened
            .replication_file()
            .followers
            .contains_key("ephemeral")
    );
}

#[test]
fn same_head_adopt_generation_replaces_divergent_local_quads() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");
    let stage_dir = dir.path().join("stage");

    let primary = Store::open(&p_dir, StoreOptions::default()).unwrap();
    // Clone empty dataset at commit 0 so both share the exact same dataset_id.
    materialize_capture(&primary, &r_dir);

    // Commit 1 on primary writes ("s1", "p", "primary-value").
    insert_quad(
        &primary,
        &quad("s1", "p", "primary-value"),
        Some("primary-c1"),
    );
    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);

    // Diverge replica locally at the SAME (dataset_id, seq=1) with DIFFERENT data.
    let replica = Store::open(&r_dir, StoreOptions::default()).unwrap();
    insert_quad(
        &replica,
        &quad("s1", "p", "divergent-local"),
        Some("local-c1"),
    );
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();
    assert_eq!(replica.dataset_id(), primary.dataset_id());
    assert_eq!(replica.head_commit().seq, 1);
    assert_ne!(dump_quads(&replica), dump_quads(&primary));

    // Same-head adoption MUST replace the local generation's data along with the cut hash,
    // never certifying the divergent local snapshot.
    materialize_capture(&primary, &stage_dir);
    let adopted = replica
        .adopt_generation_with_cut(&stage_dir, Some(1), Some(env1.record_hash))
        .unwrap();
    assert_eq!(adopted.seq, 1);
    assert_eq!(dump_quads(&replica), dump_quads(&primary));
    assert_eq!(
        replica.annotation(1).and_then(|a| a.message).as_deref(),
        Some("primary-c1")
    );
    assert_eq!(
        replica.replication_file().last_hash_bytes().unwrap(),
        Some(env1.record_hash)
    );

    // Subsequent commit 2 deleting the primary's quad must apply cleanly on top.
    {
        let mut tx = primary.write();
        let q_del = quad("s1", "p", "primary-value");
        let del_ids = [
            tx.intern(&q_del.subject.clone().into()).unwrap(),
            tx.intern(&q_del.predicate.clone().into()).unwrap(),
            tx.intern(&q_del.object).unwrap(),
            sparkles_core::id::Id::DEFAULT_GRAPH,
        ];
        tx.delete(del_ids).unwrap();
        let q_add = quad("s2", "p", "v2");
        let add_ids = [
            tx.intern(&q_add.subject.clone().into()).unwrap(),
            tx.intern(&q_add.predicate.clone().into()).unwrap(),
            tx.intern(&q_add.object).unwrap(),
            sparkles_core::id::Id::DEFAULT_GRAPH,
        ];
        tx.insert(add_ids).unwrap();
        tx.commit().unwrap();
    }
    let env2 = build_envelope_from_primary(&primary, 2, env1.record_hash);
    assert_eq!(replica.apply_replicated_envelopes(&[env2]).unwrap(), 2);
    assert_eq!(dump_quads(&replica), dump_quads(&primary));

    // Reopen must also preserve the adopted snapshot and catalog.
    drop(replica);
    let reopened = Store::open(&r_dir, StoreOptions::default()).unwrap();
    assert_eq!(reopened.head_commit().seq, 2);
    assert_eq!(dump_quads(&reopened), dump_quads(&primary));
}

#[test]
fn same_head_replacement_excludes_superseded_history_and_pins_across_restart() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");
    let stage_dir = dir.path().join("stage");
    let backup_old_gen = dir.path().join("backup-gen-0001");
    let opts = StoreOptions {
        history_max_generations: 6,
        ..StoreOptions::default()
    };

    let primary = Store::open(&p_dir, opts.clone()).unwrap();
    materialize_capture(&primary, &r_dir);
    let replica = Store::open(&r_dir, opts.clone()).unwrap();

    // Primary writes commits 1 and 2, compacts at commit 2 (so capture has base = 2),
    // then writes commit 3 on top of the compacted generation.
    insert_quad(&primary, &quad("s1", "p", "primary-1"), Some("p1"));
    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);
    insert_quad(&primary, &quad("s2", "p", "primary-2"), Some("p2"));
    let env2 = build_envelope_from_primary(&primary, 2, env1.record_hash);
    primary.compact().unwrap();
    insert_quad(&primary, &quad("s3", "p", "primary-3"), Some("p3"));
    let env3 = build_envelope_from_primary(&primary, 3, env2.record_hash);

    // Replica retains full history (`keep_commits = 100`) and pins divergent commit 1.
    replica
        .set_retention(sparkles_core::history::Retention {
            keep_commits: Some(100),
            ..Default::default()
        })
        .unwrap();
    insert_quad(&replica, &quad("s1", "p", "divergent-1"), Some("r1"));
    replica
        .create_snapshot_opts(
            "pin-c1",
            &sparkles_core::history::At::Commit(1),
            &sparkles_core::history::SnapshotOptions::default(),
        )
        .unwrap();
    insert_quad(&replica, &quad("s2", "p", "divergent-2"), Some("r2"));
    insert_quad(&replica, &quad("s3", "p", "divergent-3"), Some("r3"));
    replica
        .set_role(Role::Replica {
            primary: PrimaryRef {
                url: "http://127.0.0.1:3030".into(),
                dataset: "ds".into(),
            },
        })
        .unwrap();
    // Seed stale divergent record hashes on the replica for commits 1..=3.
    replica
        .note_canonical_record_hash(1, [0xA1u8; 32], true)
        .unwrap();
    replica
        .note_canonical_record_hash(2, [0xA2u8; 32], true)
        .unwrap();
    replica
        .note_canonical_record_hash(3, [0xA3u8; 32], true)
        .unwrap();

    // Save a copy of displaced gen-0001 so we can also simulate crash-before-GC on restart.
    fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let ty = entry.file_type().unwrap();
            let to = dst.join(entry.file_name());
            if ty.is_dir() {
                copy_dir_recursive(&entry.path(), &to);
            } else {
                std::fs::copy(entry.path(), to).unwrap();
            }
        }
    }
    copy_dir_recursive(&r_dir.join("gen-0001"), &backup_old_gen);

    // Same-head adoption of primary's compacted capture (head 3, base 2).
    materialize_capture(&primary, &stage_dir);
    let adopted = replica
        .adopt_generation_with_cut(&stage_dir, Some(3), Some(env3.record_hash))
        .unwrap();
    assert_eq!(adopted.seq, 3);
    assert_eq!(dump_quads(&replica), dump_quads(&primary));

    // Superseded gen-0001 must be retired on disk and excluded from history & record hashes.
    assert!(
        !r_dir.join("gen-0001").exists(),
        "same-head replacement must retire superseded gen-0001 on disk"
    );
    let rep_after = replica.replication_file();
    assert_eq!(rep_after.min_history_generation, Some(2));
    assert!(
        !rep_after.record_hashes.contains_key(&1) && !rep_after.record_hashes.contains_key(&2),
        "stale superseded record hashes must be pruned"
    );
    assert_eq!(rep_after.last_hash_bytes().unwrap(), Some(env3.record_hash));
    let hist_opts = Default::default();
    assert!(
        matches!(
            replica.snapshot_at(&sparkles_core::history::At::Commit(1), &hist_opts),
            Err(Error::HistoryGone(_))
        ),
        "retained divergent commit 1 below captured base must be HistoryGone live"
    );
    assert!(
        matches!(
            replica.snapshot_at(
                &sparkles_core::history::At::Snapshot("pin-c1".into()),
                &hist_opts
            ),
            Err(Error::HistoryGone(_))
        ),
        "pinned divergent snapshot below captured base must be HistoryGone live"
    );
    assert!(matches!(
        replica.commit_next_bnode(1),
        Err(Error::HistoryGone(_))
    ));
    drop(replica);

    // Simulate a restart where the displaced gen-0001 directory was still present on disk
    // (e.g., crash after durable replication.json update and before directory retirement).
    copy_dir_recursive(&backup_old_gen, &r_dir.join("gen-0001"));
    assert!(r_dir.join("gen-0001").is_dir());

    let reopened = Store::open(&r_dir, opts).unwrap();
    assert_eq!(reopened.head_commit().seq, 3);
    assert_eq!(dump_quads(&reopened), dump_quads(&primary));
    assert!(
        !r_dir.join("gen-0001").exists(),
        "open_history must retire superseded gen-0001 on restart"
    );
    assert!(
        matches!(
            reopened.snapshot_at(&sparkles_core::history::At::Commit(1), &hist_opts),
            Err(Error::HistoryGone(_))
        ),
        "retained divergent commit 1 must NOT reappear after restart"
    );
    assert!(
        matches!(
            reopened.snapshot_at(
                &sparkles_core::history::At::Snapshot("pin-c1".into()),
                &hist_opts
            ),
            Err(Error::HistoryGone(_))
        ),
        "pinned divergent snapshot must NOT reappear after restart"
    );
    assert!(matches!(
        reopened.commit_next_bnode(1),
        Err(Error::HistoryGone(_))
    ));

    // Commits >= captured base (2 and 3) remain readable and match the primary.
    let dump_snap = |snap: &sparkles_core::store::Snapshot| -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        snap.for_each_quad(|q| {
            let t = snap.quad_to_terms(q).unwrap();
            out.insert(format!("{} {} {}", t.subject, t.predicate, t.object));
            Ok(())
        })
        .unwrap();
        out
    };
    let (r_snap2, _) = reopened
        .snapshot_at(&sparkles_core::history::At::Commit(2), &hist_opts)
        .unwrap();
    let (p_snap2, _) = primary
        .snapshot_at(&sparkles_core::history::At::Commit(2), &hist_opts)
        .unwrap();
    assert_eq!(dump_snap(&r_snap2), dump_snap(&p_snap2));
    let (r_snap3, _) = reopened
        .snapshot_at(&sparkles_core::history::At::Commit(3), &hist_opts)
        .unwrap();
    let (p_snap3, _) = primary
        .snapshot_at(&sparkles_core::history::At::Commit(3), &hist_opts)
        .unwrap();
    assert_eq!(dump_snap(&r_snap3), dump_snap(&p_snap3));
}

#[test]
fn same_head_adoption_preserves_linked_branch_live_reopen_and_retires_after_delete() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");
    let stage_dir = dir.path().join("stage");
    let opts = StoreOptions {
        history_max_generations: 6,
        ..StoreOptions::default()
    };

    let primary = Store::open(&p_dir, opts.clone()).unwrap();
    materialize_capture(&primary, &r_dir);
    let replica = Store::open(&r_dir, opts.clone()).unwrap();

    // Primary writes commits 1 & 2, compacts at commit 2 (base = 2), then writes commit 3.
    insert_quad(&primary, &quad("s1", "p", "primary-1"), Some("p1"));
    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);
    insert_quad(&primary, &quad("s2", "p", "primary-2"), Some("p2"));
    let env2 = build_envelope_from_primary(&primary, 2, env1.record_hash);
    primary.compact().unwrap();
    insert_quad(&primary, &quad("s3", "p", "primary-3"), Some("p3"));
    let env3 = build_envelope_from_primary(&primary, 3, env2.record_hash);

    // Existing primary-turned-replica has a linked branch holding `gen-0001` via `link.json`.
    insert_quad(&replica, &quad("s1", "p", "divergent-1"), Some("r1"));
    replica
        .create_branch(
            "linked-b1",
            &sparkles_core::branch::BranchOptions::default(),
        )
        .unwrap();
    {
        let b = replica.branch("linked-b1").unwrap();
        insert_quad(&b, &quad("sb", "p", "branch-quad"), Some("b1"));
    }
    insert_quad(&replica, &quad("s2", "p", "divergent-2"), Some("r2"));
    insert_quad(&replica, &quad("s3", "p", "divergent-3"), Some("r3"));
    replica
        .set_role(Role::Replica {
            primary: PrimaryRef {
                url: "http://127.0.0.1:3030".into(),
                dataset: "ds".into(),
            },
        })
        .unwrap();

    // Live same-head adoption: main switches to gen-0002, excludes gen-0001 from main
    // history reads, and preserves gen-0001 on disk for `linked-b1`.
    materialize_capture(&primary, &stage_dir);
    let adopted = replica
        .adopt_generation_with_cut(&stage_dir, Some(3), Some(env3.record_hash))
        .unwrap();
    assert_eq!(adopted.seq, 3);
    assert_eq!(dump_quads(&replica), dump_quads(&primary));
    assert!(
        r_dir.join("gen-0001").is_dir(),
        "live same-head adoption must keep superseded gen-0001 on disk while linked branch holds it"
    );
    let hist_opts = Default::default();
    assert!(matches!(
        replica.snapshot_at(&sparkles_core::history::At::Commit(1), &hist_opts),
        Err(Error::HistoryGone(_))
    ));
    assert!(matches!(
        replica.commit_next_bnode(1),
        Err(Error::HistoryGone(_))
    ));
    {
        let b = replica
            .branch("linked-b1")
            .expect("linked branch must open live after same-head adoption");
        let b_quads = dump_quads(&b);
        assert!(b_quads.iter().any(|q| q.contains("divergent-1")));
        assert!(b_quads.iter().any(|q| q.contains("branch-quad")));
    }
    drop(replica);

    // Reopen must keep gen-0001 on disk for `linked-b1` while still excluding it from main history.
    let reopened = Store::open(&r_dir, opts.clone()).unwrap();
    assert_eq!(reopened.head_commit().seq, 3);
    assert_eq!(dump_quads(&reopened), dump_quads(&primary));
    assert!(
        r_dir.join("gen-0001").is_dir(),
        "reopen must preserve superseded gen-0001 on disk while linked branch holds it"
    );
    assert!(matches!(
        reopened.snapshot_at(&sparkles_core::history::At::Commit(1), &hist_opts),
        Err(Error::HistoryGone(_))
    ));
    assert!(matches!(
        reopened.commit_next_bnode(1),
        Err(Error::HistoryGone(_))
    ));
    {
        let b = reopened
            .branch("linked-b1")
            .expect("linked branch must open cleanly after reopen");
        let b_quads = dump_quads(&b);
        assert!(b_quads.iter().any(|q| q.contains("divergent-1")));
        assert!(b_quads.iter().any(|q| q.contains("branch-quad")));
    }

    // Once the linked branch is deleted, `collect_history` must retire superseded gen-0001.
    reopened.delete_branch("linked-b1", true).unwrap();
    assert!(
        !r_dir.join("gen-0001").exists(),
        "superseded gen-0001 must be retired once the linked branch hold is released"
    );
}

#[test]
fn same_head_adoption_fences_stale_epoch_hash_cache_writes() {
    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");
    let stage_dir = dir.path().join("stage");
    let opts = StoreOptions::default();

    let primary = Store::open(&p_dir, opts.clone()).unwrap();
    materialize_capture(&primary, &r_dir);
    let replica = Store::open(&r_dir, opts.clone()).unwrap();

    insert_quad(&primary, &quad("s1", "p", "primary-1"), Some("p1"));
    let env1 = build_envelope_from_primary(&primary, 1, [0u8; 32]);
    insert_quad(&primary, &quad("s2", "p", "primary-2"), Some("p2"));
    let env2 = build_envelope_from_primary(&primary, 2, env1.record_hash);

    insert_quad(&replica, &quad("s1", "p", "old-1"), Some("r1"));
    insert_quad(&replica, &quad("s2", "p", "old-2"), Some("r2"));
    replica
        .set_role(Role::Replica {
            primary: PrimaryRef {
                url: "http://127.0.0.1:3030".into(),
                dataset: "ds".into(),
            },
        })
        .unwrap();

    // Sample epoch BEFORE same-head replacement (like an in-flight cascade worker).
    let old_epoch = replica.history_epoch();
    assert!(old_epoch.is_stable());
    assert!(replica.check_history_epoch(old_epoch));

    materialize_capture(&primary, &stage_dir);
    replica
        .adopt_generation_with_cut(&stage_dir, Some(2), Some(env2.record_hash))
        .unwrap();

    assert!(!replica.check_history_epoch(old_epoch));
    let new_epoch = replica.history_epoch();
    assert!(new_epoch.is_stable());
    assert_ne!(new_epoch, old_epoch);

    // Late cache write with the stale epoch MUST be refused and must NOT overwrite the cut hash.
    let stale_hash = [0xDEu8; 32];
    assert!(
        !replica
            .note_canonical_record_hash_for_epoch(2, stale_hash, true, old_epoch)
            .unwrap(),
        "stale epoch hash write must be rejected after same-head adoption"
    );
    assert_eq!(
        replica.canonical_record_hash(2).unwrap(),
        Some(env2.record_hash)
    );
    drop(replica);

    // Persisted replication.json must retain the verified cut hash across restart.
    let reopened = Store::open(&r_dir, opts).unwrap();
    assert_eq!(
        reopened.canonical_record_hash(2).unwrap(),
        Some(env2.record_hash)
    );
    assert_eq!(
        reopened.replication_file().last_hash_bytes().unwrap(),
        Some(env2.record_hash)
    );
}

/// Commit `n` small transactions to `store`, allocating a blank node in every other one so
/// the historical `next_bnode` counters differ between commits.
fn commit_small_bnode_txns(store: &Store, from: usize, n: usize) {
    for i in from..from + n {
        let mut w = store
            .try_write_with(CommitKind::Update, WriteOptions::default())
            .unwrap();
        let p = w.intern(&ex("p").into()).unwrap();
        let o = w
            .intern(&Term::Literal(Literal::new_simple_literal(format!("v{i}"))))
            .unwrap();
        let s = if i % 2 == 0 {
            w.new_bnode()
        } else {
            w.intern(&ex(&format!("s{i}")).into()).unwrap()
        };
        w.insert([s, p, o, sparkles_core::id::Id::DEFAULT_GRAPH])
            .unwrap();
        w.commit().unwrap();
    }
}

/// [`build_envelope_from_primary`] with the `next_bnode` counter given.
fn build_envelope_with_next_bnode(
    primary: &Store,
    seq: u64,
    parent_hash: [u8; 32],
    next_bnode: u64,
) -> ReplicationEnvelope {
    let info = primary.commit(seq).expect("commit exists");
    let ann = primary.annotation(seq);
    let diff = primary
        .diff(
            &At::Commit(seq - 1),
            &At::Commit(seq),
            &DiffOptions::default(),
        )
        .expect("diff available");
    let rc = ReplicatedCommit {
        commit: info,
        next_bnode,
        message: ann.as_ref().and_then(|a| a.message.clone()),
        digest: ann.as_ref().and_then(|a| a.digest),
        changes: diff.iter().collect(),
    };
    ReplicationEnvelope::data_commit(primary.origin_dataset_id(seq), seq, parent_hash, rc)
}

fn envelope_wire(env: &ReplicationEnvelope, binary: bool) -> Vec<u8> {
    let mut wire = Vec::new();
    {
        let mut pw = PatchWriter::new(&mut wire, binary);
        write_envelope(&mut pw, env).unwrap();
    }
    wire
}

/// The outcome of a `next_bnode` lookup, comparable across the two readers.
fn nb_outcome(r: sparkles_core::error::Result<u64>) -> Result<u64, String> {
    r.map_err(|e| match e {
        Error::HistoryGone(_) => "history-gone".to_string(),
        other => format!("{other:?}"),
    })
}

#[test]
fn commit_next_bnodes_late_catchup_walks_the_log_once_with_identical_envelopes() {
    use sparkles_core::store::next_bnode_stats;

    let dir = TempDir::new().unwrap();
    let p_dir = dir.path().join("primary");
    let r_dir = dir.path().join("replica");
    let primary = Store::open(&p_dir, StoreOptions::default()).unwrap();
    materialize_capture(&primary, &r_dir);
    let replica = Store::open(&r_dir, StoreOptions::default()).unwrap();
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();

    // 200 earlier commits, then the 1,000 a late follower asks for, all in one log.
    commit_small_bnode_txns(&primary, 0, 200);
    commit_small_bnode_txns(&primary, 200, 1000);
    let head = primary.head_commit().seq;
    assert_eq!(head, 1200);

    // The per-commit lookup reads the whole log for every commit.
    next_bnode_stats::reset();
    let legacy: Vec<u64> = (201..=head)
        .map(|s| primary.commit_next_bnode(s).unwrap())
        .collect();
    let legacy_stats = next_bnode_stats::get();
    assert_eq!(legacy_stats.whole_log_scans, 1000);

    // The forward walk reads each transaction of the log at most once.
    next_bnode_stats::reset();
    let mut reader = primary.commit_next_bnodes();
    let walked: Vec<u64> = (201..=head).map(|s| reader.get(s).unwrap()).collect();
    drop(reader);
    let walk_stats = next_bnode_stats::get();
    eprintln!("per-commit lookups: {legacy_stats:?}\nforward walk: {walk_stats:?}");
    assert_eq!(walked, legacy);
    assert_eq!(walk_stats.whole_log_scans, 0, "{walk_stats:?}");
    assert_eq!(walk_stats.walks_opened, 1, "{walk_stats:?}");
    assert!(
        walk_stats.walk_transactions <= head,
        "each transaction is read at most once: {walk_stats:?}"
    );
    assert!(
        walk_stats.walk_transactions * 100 < legacy_stats.whole_log_bytes / 33,
        "walk {walk_stats:?} vs whole-log reads {legacy_stats:?}"
    );

    // A walk starting near the head still reads the log once from its first
    // transaction, so that every commit it answers for follows a verified prefix.
    next_bnode_stats::reset();
    let mut reader = primary.commit_next_bnodes();
    for s in 1101..=head {
        assert_eq!(reader.get(s).unwrap(), legacy[(s - 201) as usize]);
    }
    drop(reader);
    let tail_stats = next_bnode_stats::get();
    assert_eq!(tail_stats.whole_log_scans, 0, "{tail_stats:?}");
    assert_eq!(tail_stats.walks_opened, 1, "{tail_stats:?}");
    assert_eq!(tail_stats.walk_transactions, head, "{tail_stats:?}");

    // A fresh walk asked first for commit 1024, where the sparse WAL index holds an
    // entry, answers it from one pass over commits 1 to 1024.
    next_bnode_stats::reset();
    let mut reader = primary.commit_next_bnodes();
    assert_eq!(reader.get(1024).unwrap(), legacy[1024 - 201]);
    assert_eq!(reader.get(1025).unwrap(), legacy[1025 - 201]);
    drop(reader);
    let anchor_stats = next_bnode_stats::get();
    assert_eq!(anchor_stats.whole_log_scans, 0, "{anchor_stats:?}");
    assert_eq!(anchor_stats.walks_opened, 1, "{anchor_stats:?}");
    assert_eq!(anchor_stats.walk_transactions, 1025, "{anchor_stats:?}");

    // Envelopes and record hashes match the per-commit lookup byte for byte, and a
    // follower applying them allocates blank nodes exactly as the primary did.
    let mut reader = primary.commit_next_bnodes();
    let mut parent_walk = [0u8; 32];
    let mut parent_legacy = [0u8; 32];
    let mut batch = Vec::new();
    for seq in 1..=head {
        let walk_env =
            build_envelope_with_next_bnode(&primary, seq, parent_walk, reader.get(seq).unwrap());
        let legacy_env = build_envelope_from_primary(&primary, seq, parent_legacy);
        assert_eq!(walk_env.record_hash, legacy_env.record_hash, "commit {seq}");
        for binary in [false, true] {
            assert_eq!(
                envelope_wire(&walk_env, binary),
                envelope_wire(&legacy_env, binary),
                "commit {seq}"
            );
        }
        parent_walk = walk_env.record_hash;
        parent_legacy = legacy_env.record_hash;
        batch.push(walk_env);
        if batch.len() == 100 {
            replica.apply_replicated_envelopes(&batch).unwrap();
            batch.clear();
        }
    }
    drop(reader);
    if !batch.is_empty() {
        replica.apply_replicated_envelopes(&batch).unwrap();
    }
    assert_eq!(replica.head_commit().seq, head);
    assert_eq!(dump_quads(&replica), dump_quads(&primary));
    assert_eq!(replica.next_bnode_counter(), primary.next_bnode_counter());
    for seq in [1, 2, 200, 201, 777, 1199, head] {
        assert_eq!(
            replica.commit_next_bnode(seq).unwrap(),
            primary.commit_next_bnode(seq).unwrap(),
            "commit {seq}"
        );
    }
}

#[test]
fn commit_next_bnodes_matches_per_commit_lookup_across_generations_pruning_and_damage() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("primary");
    let opts = StoreOptions {
        bulk_threshold: 1,
        history_max_generations: 8,
        ..StoreOptions::default()
    };
    let primary = Store::open(&db, opts.clone()).unwrap();
    // Keep every generation while the readers compare.
    primary
        .record_follower("keep-history", 0, 0, None, None, 3_600_000)
        .unwrap();

    let compare = |store: &Store, what: &str| {
        let head = store.head_commit().seq;
        let legacy: Vec<_> = (0..=head + 1)
            .map(|s| nb_outcome(store.commit_next_bnode(s)))
            .collect();
        let mut reader = store.commit_next_bnodes();
        let walked: Vec<_> = (0..=head + 1).map(|s| nb_outcome(reader.get(s))).collect();
        assert_eq!(walked, legacy, "{what}");
        // Starting the walk at every commit agrees as well.
        for start in 0..=head {
            let mut reader = store.commit_next_bnodes();
            for s in start..=(start + 3).min(head) {
                assert_eq!(
                    nb_outcome(reader.get(s)),
                    legacy[s as usize],
                    "{what}: commit {s} from {start}"
                );
            }
        }
    };

    // Generation 1: ordinary commits.
    commit_small_bnode_txns(&primary, 0, 6);
    // A bulk load starts a new generation whose base is the bulk commit.
    primary
        .load(&[Source::from_bytes(
            b"<http://example.org/bk1> <http://example.org/p> \"bulk-1\" .\n\
              <http://example.org/bk2> <http://example.org/p> \"bulk-2\" .\n\
              <http://example.org/bk3> <http://example.org/p> \"bulk-3\" .\n\
              <http://example.org/bk4> <http://example.org/p> \"bulk-4\" .\n\
              <http://example.org/bk5> <http://example.org/p> \"bulk-5\" .\n\
              <http://example.org/bk6> <http://example.org/p> \"bulk-6\" .\n"
                .to_vec(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let bulk_seq = primary.head_commit().seq;
    assert!(primary.commit(bulk_seq).unwrap().bulk, "commit {bulk_seq}");
    commit_small_bnode_txns(&primary, 6, 5);
    // Compaction seals the live log at the head and starts another generation.
    primary.compact().unwrap();
    commit_small_bnode_txns(&primary, 11, 5);
    compare(&primary, "after bulk load and compaction");

    // A reader whose walk opened on the live log keeps agreeing when compaction replaces
    // the live generation between two lookups.
    {
        let head = primary.head_commit().seq;
        let mut reader = primary.commit_next_bnodes();
        let before = reader.get(head - 1).unwrap();
        assert_eq!(before, primary.commit_next_bnode(head - 1).unwrap());
        primary.compact().unwrap();
        commit_small_bnode_txns(&primary, 16, 3);
        for s in head..=primary.head_commit().seq {
            assert_eq!(
                nb_outcome(reader.get(s)),
                nb_outcome(primary.commit_next_bnode(s)),
                "commit {s} across a generation switch"
            );
        }
    }
    compare(&primary, "after a second compaction");

    // Pruning old generations: both readers report the same gone commits.
    let head = primary.head_commit().seq;
    primary
        .record_follower("keep-history", head, head, None, None, 3_600_000)
        .unwrap();
    primary.prune_commits().unwrap();
    compare(&primary, "after pruning");
    drop(primary);

    // Damage in the middle of a sealed generation's log: neither reader answers past it.
    let reopened = Store::open(&db, opts.clone()).unwrap();
    compare(&reopened, "after reopen");
    let mut sealed: Vec<_> = std::fs::read_dir(&db)
        .unwrap()
        .filter_map(|e| {
            let p = e.unwrap().path();
            let name = p.file_name()?.to_str()?.to_string();
            (name.starts_with("gen-") && p.join("wal.log").exists()).then_some(p)
        })
        .collect();
    sealed.sort();
    let live = db.join(std::fs::read_to_string(db.join("CURRENT")).unwrap().trim());
    drop(reopened);
    if let Some(gen_dir) = sealed.iter().find(|p| **p != live) {
        let wal = gen_dir.join("wal.log");
        let mut bytes = std::fs::read(&wal).unwrap();
        // Flip a byte inside the third record after the header: a data record of the
        // first transaction, so its checksum no longer matches.
        let at = 33 * 2 + 5;
        if bytes.len() > at {
            bytes[at] ^= 0xff;
            std::fs::write(&wal, &bytes).unwrap();
        }
    }
    let damaged = Store::open(&db, opts).unwrap();
    compare(&damaged, "after damage to a sealed log");
}

/// A reader whose walk is inside a sealed generation stops answering from that log once
/// history collection removes the generation, and reports `HistoryGone` as the per-commit
/// lookup does, although it still holds the removed log open.
#[test]
fn commit_next_bnodes_reports_history_gone_after_collection_removes_an_open_log() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("primary");
    let primary = Store::open(&db, StoreOptions::default()).unwrap();
    primary
        .record_follower("keep-history", 0, 0, None, None, 3_600_000)
        .unwrap();
    commit_small_bnode_txns(&primary, 0, 6);
    let sealed_end = primary.head_commit().seq;
    let live_before = std::fs::read_to_string(db.join("CURRENT")).unwrap();
    primary.compact().unwrap();
    let sealed_dir = db.join(live_before.trim());
    assert!(sealed_dir.join("wal.log").exists());
    commit_small_bnode_txns(&primary, 6, 3);

    // The walk opens on the sealed log and answers commit 2 from it.
    primary.commit_next_bnode(3).unwrap();
    let mut reader = primary.commit_next_bnodes();
    assert_eq!(
        reader.get(2).unwrap(),
        primary.commit_next_bnode(2).unwrap()
    );

    // Release the follower's hold and collect: the sealed generation goes.
    let head = primary.head_commit().seq;
    primary
        .record_follower("keep-history", head, head, None, None, 3_600_000)
        .unwrap();
    primary.history_tick().unwrap();
    assert!(
        !sealed_dir.exists(),
        "history collection removed {}",
        sealed_dir.display()
    );
    assert!(matches!(
        primary.commit_next_bnode(3),
        Err(Error::HistoryGone(_))
    ));

    // The same reader reports the next commit of the removed log gone instead of reading
    // it from the descriptor it still holds.
    assert!(
        matches!(reader.get(3), Err(Error::HistoryGone(_))),
        "commit 3 after collection"
    );
    for s in 4..sealed_end {
        assert!(
            matches!(reader.get(s), Err(Error::HistoryGone(_))),
            "commit {s}"
        );
    }
    // Commits of the live generation still come from its log.
    for s in sealed_end + 1..=head {
        assert_eq!(
            reader.get(s).unwrap(),
            primary.commit_next_bnode(s).unwrap(),
            "commit {s}"
        );
    }
}

/// Adopting a different history at the same head drops the change log. A history cursor
/// open across the adoption fails instead of ending early.
#[test]
fn same_head_adoption_between_two_pulls_fails_the_open_history_cursor() {
    use sparkles_core::sparql::update::update;
    use sparkles_core::sparql::{CursorOptions, FallbackPolicy, QueryOptions, select_cursor};
    let dir = TempDir::new().unwrap();
    let (r_dir, stage_dir) = (dir.path().join("replica"), dir.path().join("stage"));
    let primary = Store::open(&dir.path().join("primary"), StoreOptions::default()).unwrap();
    materialize_capture(&primary, &r_dir);
    let replica = Store::open(&r_dir, StoreOptions::default()).unwrap();
    let mut hash = [0u8; 32];
    // the first commit fills a page of the cursor, which reads the others later
    const FIRST: usize = 5_000;
    let insert = |store: &Store, n: u64, o: &str| {
        let count = if n == 1 { FIRST } else { 1 };
        let body: String = (0..count)
            .map(|i| format!("<urn:s{n}x{i}> <urn:p> \"{o}\" . "))
            .collect();
        update(
            store,
            &format!("INSERT DATA {{ {body} }}"),
            &QueryOptions::default(),
        )
        .unwrap();
    };
    for n in 1..=8 {
        insert(&primary, n, "primary");
        hash = build_envelope_from_primary(&primary, n, hash).record_hash;
        insert(&replica, n, "divergent");
    }
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();
    let q = "PREFIX hist: <urn:x-sparkles:history#> \
             SELECT ?s ?c { SERVICE hist:changes { << ?s ?p ?o >> hist:commit ?c } }";
    let mut cursor = select_cursor(
        replica.snapshot(),
        q,
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
        &CursorOptions {
            batch_rows: 1,
            fallback: FallbackPolicy::RejectMaterialization,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cursor.next_batch().unwrap().unwrap().len(), 1);
    materialize_capture(&primary, &stage_dir);
    replica
        .adopt_generation_with_cut(&stage_dir, Some(8), Some(hash))
        .unwrap();
    let mut seen = 1;
    let error = loop {
        match cursor.next_batch() {
            Ok(Some(b)) => seen += b.len(),
            Ok(None) => panic!("the cursor ended after {seen} of {} changes", FIRST + 7),
            Err(e) => break e,
        }
    };
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("replaced")),
        "{error}"
    );
    assert!(seen <= FIRST, "{seen}");
}

/// A replica cloned from an empty primary, with `n` commits already on the primary and
/// their chained envelopes.
fn replica_with_envelopes(dir: &Path, n: u64) -> (Store, Store, Vec<ReplicationEnvelope>) {
    let primary = Store::open(&dir.join("primary"), StoreOptions::default()).unwrap();
    let replica = clone_via_capture(&primary, &dir.join("replica"));
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();
    let mut parent = [0u8; 32];
    let envelopes = (1..=n)
        .map(|seq| {
            insert_quad(&primary, &quad(&format!("s{seq}"), "p", "v"), None);
            let env = build_envelope_from_primary(&primary, seq, parent);
            parent = env.record_hash;
            env
        })
        .collect();
    (primary, replica, envelopes)
}

fn data_of(env: &ReplicationEnvelope) -> ReplicatedCommit {
    match &env.variant {
        EnvelopeVariant::DataCommit(rc) => rc.clone(),
        other => panic!("expected a data commit, got {other:?}"),
    }
}

/// A record whose hash is valid and whose parent matches, but whose position skips one,
/// names a record the replica never received. Data and bulk records are both refused.
#[test]
fn reject_position_holes() {
    let dir = TempDir::new().unwrap();
    let (primary, replica, envs) = replica_with_envelopes(dir.path(), 2);
    let id = primary.dataset_id();
    replica.apply_replicated_envelopes(&envs[..1]).unwrap();

    let jump = ReplicationEnvelope::data_commit(id, 3, envs[0].record_hash, data_of(&envs[1]));
    jump.verify().unwrap();
    let before = replica.replication_file();
    assert!(matches!(
        replica.apply_replicated_envelopes(&[jump]),
        Err(Error::Conflict(_))
    ));
    // A hole inside one page refuses the whole page.
    let settings =
        ReplicationEnvelope::settings_update(id, 2, envs[0].record_hash, "t".into(), vec![]);
    let hole = ReplicationEnvelope::data_commit(id, 4, settings.record_hash, data_of(&envs[1]));
    assert!(matches!(
        replica.apply_replicated_envelopes(&[settings.clone(), hole]),
        Err(Error::Conflict(_))
    ));

    let rc = data_of(&envs[1]);
    let bulk = |pos| {
        let mut info = rc.commit;
        info.bulk = true;
        ReplicationEnvelope::bulk_copy(
            id,
            pos,
            envs[0].record_hash,
            info,
            rc.next_bnode,
            None,
            None,
        )
    };
    assert!(matches!(
        replica.validate_bulk_copy_envelope(&bulk(3)),
        Err(Error::Conflict(_))
    ));
    replica.validate_bulk_copy_envelope(&bulk(2)).unwrap();
    assert_eq!(replica.replication_file(), before);
    assert_eq!(replica.head_commit().seq, 1);

    // A page that carries settings between data commits stays valid.
    let next = ReplicationEnvelope::data_commit(id, 3, settings.record_hash, data_of(&envs[1]));
    assert_eq!(
        replica
            .apply_replicated_envelopes(&[settings, next])
            .unwrap(),
        2
    );
}

#[test]
fn format_1_records_name_main_only() {
    let dir = TempDir::new().unwrap();
    let (_primary, replica, envs) = replica_with_envelopes(dir.path(), 1);
    let mut env = envs[0].clone();
    env.branch_id = uuid::Uuid::from_u128(7);
    env.record_hash = sparkles_core::replication::compute_envelope_hash(
        env.format,
        env.dataset_id,
        env.branch_id,
        env.stream_pos,
        env.parent_record_hash,
        &env.variant,
    );
    env.verify().unwrap();
    assert!(matches!(
        replica.apply_replicated_envelopes(&[env]),
        Err(Error::Diverged(_))
    ));
    assert_eq!(replica.head_commit().seq, 0);
}

/// `apply_replicated` positions a fresh commit after the durable cursor, which settings
/// records move past the commit sequence.
#[test]
fn unpositioned_apply_follows_a_mixed_cursor() {
    let dir = TempDir::new().unwrap();
    let (primary, replica, envs) = replica_with_envelopes(dir.path(), 2);
    let id = primary.dataset_id();
    let settings = ReplicationEnvelope::settings_update(id, 1, [0; 32], "t".into(), vec![]);
    let first = ReplicationEnvelope::data_commit(id, 2, settings.record_hash, data_of(&envs[0]));
    replica
        .apply_replicated_envelopes(&[settings, first])
        .unwrap();
    assert_eq!(replica.apply_replicated(&[data_of(&envs[1])]).unwrap(), 2);
    assert_eq!(replica.replication_file().applied_stream_pos, 3);
    // The retry cannot be positioned from its sequence.
    assert!(matches!(
        replica.apply_replicated(&[data_of(&envs[1])]),
        Err(Error::Conflict(_))
    ));
}
