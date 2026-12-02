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
    CaptureManifest, LineageCheck, LineageEntry, PendingPromotion, PrimaryRef, REPLICATION_FORMAT,
    REPLICATION_RECORD_FORMAT, ReplicatedCommit, ReplicationEnvelope, Role, check_lineage,
    compute_envelope_hash, read_envelopes, read_replication_file, write_envelope,
    write_replication_file,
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
        next_bnode: primary.next_bnode_counter(),
        message: ann.as_ref().and_then(|a| a.message.clone()),
        digest: ann.as_ref().and_then(|a| a.digest),
        changes,
    };
    ReplicationEnvelope::data_commit(primary.dataset_id(), seq, parent_hash, rc)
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
        minimum_reader: 1,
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
        files: vec![CaptureFileEntry {
            path: "dataset.json".into(),
            kind: "meta".into(),
            size: 128,
        }],
    };
    valid.validate().unwrap();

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
    let replica = clone_via_capture(&primary, &r_dir);
    replica
        .set_role(Role::Replica {
            primary: primary_ref(),
        })
        .unwrap();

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
    let env_bad_add = ReplicationEnvelope::data_commit(primary.dataset_id(), 2, [0u8; 32], bad_add);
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
    let env_bad_del = ReplicationEnvelope::data_commit(primary.dataset_id(), 2, [0u8; 32], bad_del);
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
        ReplicationEnvelope::data_commit(primary.dataset_id(), 2, [0u8; 32], bad_count);
    assert!(matches!(
        replica.apply_replicated_envelopes(&[env_bad_count]),
        Err(Error::Diverged(_))
    ));
    assert_eq!(replica.head_commit().seq, 1);

    // 4. Broken recordHash chain after applying a valid commit must fail with Diverged.
    insert_quad(&primary, &quad("s2", "p", "v2"), None);
    let env2 = build_envelope_from_primary(&primary, 2, [0u8; 32]);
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

    let r1 = clone_via_capture(&primary, &r1_dir);
    r1.set_role(Role::Replica {
        primary: primary_ref(),
    })
    .unwrap();
    let r2 = clone_via_capture(&primary, &r2_dir);
    r2.set_role(Role::Replica {
        primary: primary_ref(),
    })
    .unwrap();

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

    // Now r2 can apply r1's post-promotion commit 2!
    let env2 = build_envelope_from_primary(&r1, 2, [0u8; 32]);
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
