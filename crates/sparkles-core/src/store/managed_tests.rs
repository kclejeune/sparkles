//! The managed-graph boundary (spec C25 §5 and §7): every ordinary write path refuses
//! to change a managed graph, a capability admits its owner's writes only, the
//! registry fails closed when it cannot be enforced, and enabling it is crash safe.

use super::*;
use crate::branch::{BranchOptions, MergeOptions};
use crate::guard::WriteOptions;
use crate::io::{RdfFormat, Source};
use crate::managed::{ManagedErrorKind, OwnerEntry, OwnerKind};
use oxrdf::{Literal, NamedNode, Term};

const M: &str = "urn:managed";
const T: &str = "urn:test-owned";
const SETTINGS: &[u8] = br#"{"format":1,"profile":1}"#;
const OLD: &[u8] = br#"{"format":1,"profile":1,"note":"old"}"#;
const NEW: &[u8] = br#"{"format":1,"profile":1,"note":"new"}"#;

fn entry(graphs: &[&str], settings: &[u8]) -> OwnerEntry {
    OwnerEntry::for_settings(1, graphs.iter().map(|g| g.to_string()).collect(), settings)
}

fn enable(s: &Store, graphs: &[&str]) -> crate::managed::ManagedGraphs {
    s.enable_managed(OwnerKind::Evidence, entry(graphs, SETTINGS), SETTINGS)
        .unwrap()
}

fn managed_code(r: Result<impl std::fmt::Debug>) -> &'static str {
    match r {
        Err(Error::Managed(m)) => m.code,
        r => panic!("not a managed-graph refusal: {r:?}"),
    }
}

fn upd(s: &Store, update: &str) -> Result<crate::sparql::update::UpdateStats> {
    crate::sparql::update::update(s, update, &crate::sparql::QueryOptions::default())
}

fn nq(lines: &str) -> Source {
    Source::from_bytes(lines.as_bytes().to_vec(), RdfFormat::NQuads, None)
}

/// Insert `<urn:s> <urn:p> "v"` into graph `g` (`None`: the default graph).
fn put(txn: &mut WriteTxn<'_>, g: Option<&str>, v: &str) {
    let s = txn
        .intern(&Term::NamedNode(NamedNode::new("urn:s").unwrap()))
        .unwrap();
    let p = txn
        .intern(&Term::NamedNode(NamedNode::new("urn:p").unwrap()))
        .unwrap();
    let o = txn
        .intern(&Term::Literal(Literal::new_simple_literal(v)))
        .unwrap();
    let g = match g {
        Some(g) => txn
            .intern(&Term::NamedNode(NamedNode::new(g).unwrap()))
            .unwrap(),
        None => Id::DEFAULT_GRAPH,
    };
    txn.insert([s, p, o, g]).unwrap();
}

fn count(s: &Store, g: &str) -> u64 {
    let snap = s.snapshot();
    snap.lookup_iri(g)
        .map_or(0, |g| snap.count(Perm::Gspo, &[g.0]).unwrap())
}

/// A persistent dataset with a quad in `M`, the default graph and `urn:free`, and a
/// branch `dev` created before anything is managed.
fn setup() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    s.load(&[nq(&format!(
        "<urn:s> <urn:p> \"m\" <{M}> .\n<urn:s> <urn:p> \"d\" .\n<urn:s> <urn:p> \"f\" <urn:free> .\n"
    ))])
    .unwrap();
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    (dir, s)
}

#[test]
fn sparql_updates_cannot_change_a_managed_graph() {
    let (_dir, s) = setup();
    enable(&s, &[M]);
    let head = s.head_commit().seq;
    assert_eq!(
        managed_code(upd(
            &s,
            &format!("INSERT DATA {{ GRAPH <{M}> {{ <urn:x> <urn:p> 1 }} }}")
        )),
        "profile-managed-graph"
    );
    assert_eq!(
        managed_code(upd(
            &s,
            &format!("DELETE WHERE {{ GRAPH <{M}> {{ ?s ?p ?o }} }}")
        )),
        "profile-managed-graph"
    );
    assert_eq!(
        managed_code(upd(&s, &format!("DROP GRAPH <{M}>"))),
        "profile-managed-graph"
    );
    assert_eq!(managed_code(upd(&s, "CLEAR ALL")), "profile-managed-graph");
    assert_eq!((s.head_commit().seq, count(&s, M)), (head, 1));
    // other graphs stay writable
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 1 } <urn:x> <urn:p> 2 }",
    )
    .unwrap();
    assert_eq!(count(&s, "urn:free"), 2);
}

#[test]
fn validation_bypass_and_dry_runs_meet_the_boundary() {
    let (_dir, s) = setup();
    enable(&s, &[M]);
    let mut t = s.write_with(
        CommitKind::Transaction,
        WriteOptions {
            bypass_validation: true,
            ..Default::default()
        },
    );
    put(&mut t, Some(M), "bypassed");
    assert_eq!(managed_code(t.commit()), "profile-managed-graph");
    // a preview shows the refusal the commit would meet
    let mut t = s.write_with(
        CommitKind::Transaction,
        WriteOptions {
            dry_run: Some(Default::default()),
            ..Default::default()
        },
    );
    put(&mut t, Some(M), "previewed");
    assert_eq!(managed_code(t.commit()), "profile-managed-graph");
    assert_eq!(count(&s, M), 1);
}

#[test]
fn bulk_loads_and_replacements_are_refused() {
    let s = Store::in_memory(StoreOptions::default());
    enable(&s, &[M]);
    // a load into an empty store is a bulk rebuild, refused as the build reads the quad
    let r = s.load(&[nq(&format!(
        "<urn:a> <urn:p> \"1\" .\n<urn:s> <urn:p> \"x\" <{M}> .\n"
    ))]);
    assert_eq!(managed_code(r), "profile-managed-graph");
    assert!(s.snapshot().is_empty());
    s.load(&[nq("<urn:a> <urn:p> \"1\" <urn:free> .\n")])
        .unwrap();
    // a bulk replacement of the managed graph or of everything
    let opts = StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let b = Store::open(&dir.path().join("b"), opts).unwrap();
    b.load(&[nq(&format!("<urn:s> <urn:p> \"m\" <{M}> .\n"))])
        .unwrap();
    enable(&b, &[M]);
    let source = || nq("<urn:s> <urn:p> \"new\" .\n<urn:s> <urn:p> \"new2\" .\n");
    assert_eq!(
        managed_code(b.replace(ReplaceTarget::All, &[source()])),
        "profile-managed-graph"
    );
    assert_eq!(
        managed_code(b.replace(
            ReplaceTarget::Named(NamedNode::new(M).unwrap()),
            &[source()]
        )),
        "profile-managed-graph"
    );
    assert_eq!(
        managed_code(b.load(&[nq(&format!(
            "<urn:s> <urn:p> \"a\" <{M}> .\n<urn:s> <urn:p> \"b\" <{M}> .\n"
        ))])),
        "profile-managed-graph"
    );
    b.replace(ReplaceTarget::Default, &[source()]).unwrap();
    assert_eq!(count(&b, M), 1);
}

#[test]
fn rdf_patches_are_refused() {
    let (_dir, s) = setup();
    enable(&s, &[M]);
    let patch = format!("A <urn:s> <urn:p> \"patched\" <{M}> .\n");
    assert_eq!(
        managed_code(s.apply_patch(patch.as_bytes(), &Default::default())),
        "profile-managed-graph"
    );
    let patch = format!("D <urn:s> <urn:p> \"m\" <{M}> .\n");
    assert_eq!(
        managed_code(s.apply_patch(patch.as_bytes(), &Default::default())),
        "profile-managed-graph"
    );
    assert_eq!(count(&s, M), 1);
}

#[test]
fn branches_merges_and_replays_carry_no_exemption() {
    let (_dir, s) = setup();
    let dev = s.branch("dev").unwrap();
    // dev was created before the registry, and changed the graph before it too
    let mut t = dev.write();
    put(&mut t, Some(M), "from dev");
    let picked = t.commit().unwrap().commit.seq;
    enable(&s, &[M]);
    // the branch shares main's registry
    let mut t = dev.write();
    put(&mut t, Some(M), "after");
    assert_eq!(managed_code(t.commit()), "profile-managed-graph");
    // a branch created after the registry is protected as well
    s.create_branch("late", &BranchOptions::default()).unwrap();
    let late = s.branch("late").unwrap();
    assert_eq!(
        managed_code(upd(
            &late,
            &format!("INSERT DATA {{ GRAPH <{M}> {{ <urn:x> <urn:p> 1 }} }}")
        )),
        "profile-managed-graph"
    );
    let head = s.head_commit().seq;
    let o = MergeOptions::default();
    assert_eq!(
        managed_code(s.preview_merge("dev", "main", &o)),
        "profile-managed-graph"
    );
    assert_eq!(
        managed_code(s.merge("dev", "main", &o)),
        "profile-managed-graph"
    );
    let squash = MergeOptions {
        squash: true,
        ..Default::default()
    };
    assert_eq!(
        managed_code(s.merge("dev", "main", &squash)),
        "profile-managed-graph"
    );
    let replay = MergeOptions {
        replay: true,
        ..Default::default()
    };
    assert_eq!(
        managed_code(s.merge("dev", "main", &replay)),
        "profile-managed-graph"
    );
    let replay_dry = MergeOptions {
        replay: true,
        write: WriteOptions {
            dry_run: Some(Default::default()),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        managed_code(s.merge("dev", "main", &replay_dry)),
        "profile-managed-graph"
    );
    assert_eq!(
        managed_code(s.cherry_pick("dev", picked, "main", &o)),
        "profile-managed-graph"
    );
    assert_eq!(
        managed_code(s.preview_cherry_pick("dev", picked, "main", &o)),
        "profile-managed-graph"
    );
    assert_eq!((s.head_commit().seq, count(&s, M)), (head, 1));
}

#[test]
fn capabilities_admit_only_their_owner_and_registry() {
    let (_dir, s) = setup();
    enable(&s, &[M]);
    s.enable_managed(OwnerKind::Test, entry(&[T], b"test"), b"test")
        .unwrap();
    let op = uuid::Uuid::new_v4();
    // the owner's typed write
    let mut t = s.write();
    t.set_managed(s.managed_writer(OwnerKind::Evidence, op).unwrap())
        .unwrap();
    put(&mut t, Some(M), "typed");
    put(&mut t, Some("urn:free"), "typed");
    assert!(t.commit().unwrap().committed);
    assert_eq!(count(&s, M), 2);
    // another owner's capability
    let mut t = s.write();
    t.set_managed(s.managed_writer(OwnerKind::Test, op).unwrap())
        .unwrap();
    put(&mut t, Some(M), "wrong owner");
    assert_eq!(managed_code(t.commit()), "profile-managed-graph");
    // a capability of another dataset
    let other = Store::in_memory(StoreOptions::default());
    enable(&other, &[M]);
    let foreign = other.managed_writer(OwnerKind::Evidence, op).unwrap();
    let mut t = s.write();
    t.set_managed(foreign).unwrap();
    put(&mut t, Some(M), "foreign");
    assert_eq!(managed_code(t.commit()), "profile-managed-graph");
    // a capability of a registry that changed since
    let stale = s.managed_writer(OwnerKind::Evidence, op).unwrap();
    s.detach_managed(OwnerKind::Test, T).unwrap();
    let mut t = s.write();
    t.set_managed(stale).unwrap();
    put(&mut t, Some(M), "stale");
    assert_eq!(managed_code(t.commit()), "profile-managed-graph");
    // an owner that manages nothing here has no capability
    let unmanaged = Store::in_memory(StoreOptions::default());
    assert_eq!(
        managed_code(unmanaged.managed_writer(OwnerKind::Evidence, op)),
        "unsupported-profile"
    );
    // a capability on a dataset without a registry is foreign too
    let mut t = unmanaged.write();
    t.set_managed(s.managed_writer(OwnerKind::Evidence, op).unwrap())
        .unwrap();
    put(&mut t, None, "x");
    assert_eq!(managed_code(t.commit()), "profile-managed-graph");
    // a capability is set before any change
    let mut t = s.write();
    put(&mut t, Some("urn:free"), "first");
    assert!(
        t.set_managed(s.managed_writer(OwnerKind::Evidence, op).unwrap())
            .is_err()
    );
    drop(t);
    // reserved entry members are refused
    let mut hidden = entry(&[M], SETTINGS);
    hidden.visibility = crate::managed::Visibility::Hidden;
    assert_eq!(
        managed_code(s.enable_managed(OwnerKind::Evidence, hidden, SETTINGS)),
        "unsupported-profile"
    );
    let mut exclude = entry(&[M], SETTINGS);
    exclude.merge = crate::managed::MergePolicy::Exclude;
    assert_eq!(
        managed_code(s.enable_managed(OwnerKind::Evidence, exclude, SETTINGS)),
        "unsupported-profile"
    );
    // a detached graph takes ordinary writes again
    upd(
        &s,
        &format!("INSERT DATA {{ GRAPH <{T}> {{ <urn:x> <urn:p> 1 }} }}"),
    )
    .unwrap();
    assert_eq!(count(&s, M), 2);
    let m = s.managed_graphs().unwrap().unwrap();
    assert_eq!(m.owner_of(M), Some(OwnerKind::Evidence));
    assert_eq!(m.owner_of(T), None);
}

#[test]
fn a_stamp_names_the_commit_exactly() {
    for group_commit in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(
            &dir.path().join("ds"),
            StoreOptions {
                group_commit,
                ..Default::default()
            },
        )
        .unwrap();
        enable(&s, &[M]);
        let tick = Arc::new(std::sync::atomic::AtomicI64::new(1_000_000));
        let clock = tick.clone();
        s.set_clock(Arc::new(move || clock.fetch_add(1000, Ordering::SeqCst)));
        upd(&s, "INSERT DATA { <urn:x> <urn:p> 0 }").unwrap();
        // writers wait for the lock while the stamped transaction holds it, which
        // would make an ordinary commit join a group
        let (seq, ts, r) = std::thread::scope(|scope| {
            let mut t = s.write();
            assert!(t.managed_stamp().is_err(), "a stamp needs a capability");
            t.set_managed(
                s.managed_writer(OwnerKind::Evidence, uuid::Uuid::new_v4())
                    .unwrap(),
            )
            .unwrap();
            let (seq, ts) = t.managed_stamp().unwrap();
            for i in 1..4 {
                let s = &s;
                scope.spawn(move || {
                    upd(s, &format!("INSERT DATA {{ <urn:x{i}> <urn:p> {i} }}")).unwrap();
                });
            }
            while s.writers_waiting() < 3 {
                std::thread::yield_now();
            }
            assert_eq!(t.managed_stamp().unwrap(), (seq, ts));
            put(&mut t, Some(M), "stamped");
            (seq, ts, t.commit().unwrap())
        });
        assert_eq!((r.commit.seq, r.commit.timestamp_ms), (seq, ts));
        assert_eq!(s.commit(seq).unwrap().timestamp_ms, ts);
        assert_eq!(s.head_commit().seq, seq + 3);
    }
}

#[test]
fn enabling_raises_the_reader_and_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ds");
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    let before = crate::commit::read_dataset_versions(&root)
        .unwrap()
        .unwrap();
    assert!(before.minimum_reader < crate::managed::READER);
    enable(&s, &[M]);
    let after = crate::commit::read_dataset_versions(&root)
        .unwrap()
        .unwrap();
    assert_eq!(after.minimum_reader, 6);
    // a release that reads up to reader 5 refuses the dataset
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("dataset.json")).unwrap()).unwrap();
    assert!(matches!(
        crate::commit::check_dataset_value_as(&v, 5),
        Err(Error::Unsupported(_))
    ));
    crate::commit::check_dataset_value_as(&v, 6).unwrap();
    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("managed.json")).unwrap()).unwrap();
    assert_eq!(file["format"], 2);
    assert_eq!(file["revision"], 1);
    assert_eq!(file["owners"]["evidence"]["graphs"][0], M);
    assert_eq!(std::fs::read(root.join("evidence.json")).unwrap(), SETTINGS);
    drop(s);
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert_eq!(
        managed_code(upd(
            &s,
            &format!("INSERT DATA {{ GRAPH <{M}> {{ <urn:x> <urn:p> 1 }} }}")
        )),
        "profile-managed-graph"
    );
    // a branch of the reopened dataset shares it, and does not copy the files
    s.create_branch("b", &BranchOptions::default()).unwrap();
    let b = s.branch("b").unwrap();
    assert_eq!(
        managed_code(upd(
            &b,
            &format!("INSERT DATA {{ GRAPH <{M}> {{ <urn:x> <urn:p> 1 }} }}")
        )),
        "profile-managed-graph"
    );
    assert!(!b.root().unwrap().join("managed.json").exists());
    assert!(
        b.enable_managed(OwnerKind::Evidence, entry(&[M], SETTINGS), SETTINGS)
            .is_err()
    );
}

/// Rewrite `managed.json` (or the owner's settings) of a closed dataset at `root`.
fn edit(root: &Path, name: &str, f: impl FnOnce(&mut serde_json::Value)) {
    let path = root.join(name);
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    f(&mut v);
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
}

#[test]
fn an_unenforceable_registry_refuses_writes_and_keeps_reads() {
    type Edit = fn(&mut serde_json::Value);
    let cases: [(&str, &str, Edit, bool); 5] = [
        (
            "managed.json",
            "newer format",
            |v| v["format"] = 3.into(),
            false,
        ),
        (
            "managed.json",
            "unknown owner",
            |v| v["owners"]["widgets"] = v["owners"]["evidence"].clone(),
            false,
        ),
        (
            "managed.json",
            "unknown profile",
            |v| v["owners"]["evidence"]["profile"] = 9.into(),
            false,
        ),
        (
            "evidence.json",
            "changed settings",
            |v| v["profile"] = 2.into(),
            true,
        ),
        (
            "managed.json",
            "changed digest",
            |v| v["owners"]["evidence"]["settingsDigest"] = "sha256:00".into(),
            true,
        ),
    ];
    for (file, what, change, repairable) in cases {
        let (dir, s) = setup();
        enable(&s, &[M]);
        drop(s);
        let root = dir.path().join("ds");
        edit(&root, file, change);
        let s = Store::open(&root, StoreOptions::default())
            .unwrap_or_else(|e| panic!("{what}: the open is refused: {e}"));
        // reads continue
        assert_eq!(count(&s, M), 1, "{what}");
        assert_eq!(count(&s, "urn:free"), 1, "{what}");
        // every write of main and its branches fails closed
        let dev = s.branch("dev").unwrap();
        for store in [&s, &*dev] {
            let r = upd(
                store,
                "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 1 } }",
            );
            assert_eq!(managed_code(r), "managed-unavailable", "{what}");
            assert_eq!(
                managed_code(store.load(&[nq("<urn:x> <urn:p> \"1\" <urn:free> .\n")])),
                "managed-unavailable",
                "{what}"
            );
        }
        match s.managed_graphs() {
            Err(Error::Managed(m)) => assert_eq!(m.kind, ManagedErrorKind::Unavailable),
            r => panic!("{what}: {r:?}"),
        }
        let again = s.enable_managed(OwnerKind::Evidence, entry(&[M], SETTINGS), SETTINGS);
        if repairable {
            again.unwrap();
            upd(&s, "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 1 } }").unwrap();
        } else {
            assert_eq!(managed_code(again), "managed-unavailable", "{what}");
        }
    }
}

#[test]
fn missing_settings_cannot_repair_an_empty_format_4_registry() {
    let (dir, store) = setup();
    enable(&store, &[M]);
    drop(store);
    let root = dir.path().join("ds");
    edit(&root, "managed.json", |registry| {
        registry["format"] = 4.into()
    });
    let path = root.join("managed.json");
    let malformed = std::fs::read(&path).unwrap();
    std::fs::remove_file(root.join("evidence.json")).unwrap();
    let store = Store::open(&root, StoreOptions::default()).unwrap();
    let result = store.enable_managed(OwnerKind::Evidence, entry(&[M], SETTINGS), SETTINGS);
    assert_eq!(managed_code(result), "managed-unavailable");
    assert_eq!(std::fs::read(path).unwrap(), malformed);
    assert!(!root.join("evidence.json").exists());
}

/// Enable on a closed copy of `setup`'s dataset with a panic at `failpoint`, as a crash
/// there would stop it, then reopen.
fn crash_at(failpoint: &'static str, first: &[u8], second: &[u8]) -> (tempfile::TempDir, Store) {
    let (dir, s) = setup();
    if !first.is_empty() {
        s.enable_managed(OwnerKind::Evidence, entry(&[M], first), first)
            .unwrap();
    }
    s.set_failpoint(failpoint, Some(Arc::new(|_| panic!("crash"))));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.enable_managed(OwnerKind::Evidence, entry(&[M, T], second), second)
    }));
    assert!(r.is_err(), "{failpoint} was reached");
    s.set_failpoint(failpoint, None);
    drop(s);
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    (dir, s)
}

#[test]
fn an_interrupted_enablement_recovers_safely() {
    let insert_m = format!("INSERT DATA {{ GRAPH <{M}> {{ <urn:x> <urn:p> 1 }} }}");
    let insert_t = format!("INSERT DATA {{ GRAPH <{T}> {{ <urn:x> <urn:p> 1 }} }}");
    // before managed.json: a first enablement leaves the dataset unmanaged, with the
    // reader raised, which is safe to resume
    for fp in ["managed-reader-raised", "managed-settings-written"] {
        let (dir, s) = crash_at(fp, b"", SETTINGS);
        assert_eq!(s.managed_graphs().unwrap(), None, "{fp}");
        let v = crate::commit::read_dataset_versions(&dir.path().join("ds"))
            .unwrap()
            .unwrap();
        assert_eq!(v.minimum_reader, 6, "{fp}");
        upd(&s, &insert_m.replace("1", "0")).unwrap();
        enable(&s, &[M]);
        assert_eq!(managed_code(upd(&s, &insert_m)), "profile-managed-graph");
    }
    // a second enablement whose settings did not change keeps the old registry
    let (_dir, s) = crash_at("managed-settings-written", SETTINGS, SETTINGS);
    let m = s.managed_graphs().unwrap().unwrap();
    assert_eq!((m.revision, m.owner_of(T)), (1, None));
    assert_eq!(managed_code(upd(&s, &insert_m)), "profile-managed-graph");
    // one whose settings changed fails closed until the owner is enabled again
    let (_dir, s) = crash_at("managed-settings-written", OLD, NEW);
    assert_eq!(managed_code(upd(&s, &insert_t)), "managed-unavailable");
    s.enable_managed(OwnerKind::Evidence, entry(&[M, T], NEW), NEW)
        .unwrap();
    assert_eq!(managed_code(upd(&s, &insert_t)), "profile-managed-graph");
    // after the commit point, the new registry holds
    let (_dir, s) = crash_at("managed-published", SETTINGS, SETTINGS);
    let m = s.managed_graphs().unwrap().unwrap();
    assert_eq!((m.revision, m.owner_of(T)), (2, Some(OwnerKind::Evidence)));
    assert_eq!(managed_code(upd(&s, &insert_t)), "profile-managed-graph");
}

/// A change that stops after its settings file, on the same live store, leaves a
/// snapshot that enabling again at its revision repairs: empty at revision 0 for a
/// first enablement, and the recorded registry otherwise.
#[test]
fn an_interrupted_change_is_repaired_on_the_live_store() {
    let insert_t = format!("INSERT DATA {{ GRAPH <{T}> {{ <urn:x> <urn:p> 1 }} }}");
    for first in [&b""[..], OLD] {
        let (_dir, s) = setup();
        if !first.is_empty() {
            s.enable_managed(OwnerKind::Evidence, entry(&[M], first), first)
                .unwrap();
        }
        s.set_failpoint(
            "managed-settings-written",
            Some(Arc::new(|_| panic!("interrupted"))),
        );
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            s.enable_managed(OwnerKind::Evidence, entry(&[M, T], NEW), NEW)
        }));
        assert!(r.is_err());
        s.set_failpoint("managed-settings-written", None);
        assert_eq!(managed_code(upd(&s, &insert_t)), "managed-unavailable");
        if !first.is_empty() {
            // an in-memory clone inherits the unavailable registry without its files,
            // so it cannot be repaired from nothing
            let (clone, _) = s
                .clone_to_memory(&Default::default(), StoreOptions::default())
                .unwrap();
            assert_eq!(
                managed_code(clone.managed_snapshot()),
                "managed-unavailable"
            );
            for expected in [0, 1] {
                assert_eq!(
                    managed_code(clone.enable_managed_at(
                        OwnerKind::Evidence,
                        entry(&[T], NEW),
                        NEW,
                        expected
                    )),
                    "managed-unavailable"
                );
            }
            assert_eq!(
                managed_code(clone.enable_managed(OwnerKind::Evidence, entry(&[T], NEW), NEW)),
                "managed-unavailable"
            );
            let insert_m = format!("INSERT DATA {{ GRAPH <{M}> {{ <urn:x> <urn:p> 9 }} }}");
            assert_eq!(managed_code(upd(&clone, &insert_m)), "managed-unavailable");
        }
        let snap = s.managed_snapshot().unwrap().unwrap();
        assert!(snap.unavailable.is_some());
        let expected = if first.is_empty() { 0 } else { 1 };
        assert_eq!(snap.graphs.revision, expected);
        assert_eq!(
            snap.graphs.owner_of(M).is_some(),
            !first.is_empty(),
            "the recorded protection"
        );
        // a stale revision is still refused, the recorded one repairs
        assert!(matches!(
            s.enable_managed_at(OwnerKind::Evidence, entry(&[M, T], NEW), NEW, expected + 1),
            Err(Error::Conflict(_))
        ));
        s.enable_managed_at(OwnerKind::Evidence, entry(&[M, T], NEW), NEW, expected)
            .unwrap();
        assert_eq!(managed_code(upd(&s, &insert_t)), "profile-managed-graph");
        upd(&s, "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 2 } }").unwrap();
        let snap = s.managed_snapshot().unwrap().unwrap();
        assert_eq!(
            (snap.graphs.revision, snap.unavailable),
            (expected + 1, None)
        );
        assert_eq!(&*snap.settings[&OwnerKind::Evidence], NEW);
    }
}

#[test]
fn backups_and_clones_keep_the_protection() {
    let (dir, s) = setup();
    enable(&s, &[M]);
    let insert = format!("INSERT DATA {{ GRAPH <{M}> {{ <urn:x> <urn:p> 1 }} }}");
    // a backup restored as a directory
    let cap = s.backup_capture("t").unwrap();
    assert!(cap.file("managed.json").is_some() && cap.file("evidence.json").is_some());
    let restored = dir.path().join("restored");
    cap.write_to(&restored).unwrap();
    drop(cap);
    let r = Store::open(&restored, StoreOptions::default()).unwrap();
    assert_eq!(managed_code(upd(&r, &insert)), "profile-managed-graph");
    assert_eq!(
        crate::commit::read_dataset_versions(&restored)
            .unwrap()
            .unwrap()
            .minimum_reader,
        6
    );
    // a persistent and an in-memory clone
    let cloned = dir.path().join("cloned");
    s.clone_to(&cloned, &Default::default()).unwrap();
    let c = Store::open(&cloned, StoreOptions::default()).unwrap();
    assert_eq!(managed_code(upd(&c, &insert)), "profile-managed-graph");
    let (m, _) = s
        .clone_to_memory(&Default::default(), StoreOptions::default())
        .unwrap();
    assert_eq!(managed_code(upd(&m, &insert)), "profile-managed-graph");
    // an in-memory store's registry is in memory, and its backup carries it
    let mem = Store::in_memory(StoreOptions::default());
    mem.load(&[nq("<urn:a> <urn:p> \"1\" .\n")]).unwrap();
    enable(&mem, &[M]);
    assert_eq!(managed_code(upd(&mem, &insert)), "profile-managed-graph");
    let cap = mem
        .memory_backup_capture(
            "m",
            &backup::MemoryCaptureOptions {
                tmp_dir: dir.path().join("tmp"),
                ..Default::default()
            },
        )
        .unwrap();
    let from_memory = dir.path().join("from-memory");
    cap.write_to(&from_memory).unwrap();
    drop(cap);
    let r = Store::open(&from_memory, StoreOptions::default()).unwrap();
    assert_eq!(managed_code(upd(&r, &insert)), "profile-managed-graph");
}

/// An enablement whose files may have changed but whose registry was not installed,
/// as when a directory sync fails after a rename, fences the running dataset instead
/// of leaving it writable under the previous registry.
#[test]
fn an_uncertain_enablement_fences_the_running_dataset() {
    let insert_t = format!("INSERT DATA {{ GRAPH <{T}> {{ <urn:x> <urn:p> 1 }} }}");
    for failpoint in ["managed-settings-written", "managed-published"] {
        for already in [false, true] {
            let (_dir, s) = setup();
            let dev = s.branch("dev").unwrap();
            if already {
                enable(&s, &[M]);
            }
            s.set_failpoint(failpoint, Some(Arc::new(|_| panic!("uncertain"))));
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                s.enable_managed(OwnerKind::Evidence, entry(&[M, T], SETTINGS), SETTINGS)
            }));
            assert!(r.is_err());
            s.set_failpoint(failpoint, None);
            let what = format!("{failpoint}, registry before: {already}");
            for store in [&s, &*dev] {
                assert_eq!(
                    managed_code(upd(store, &insert_t)),
                    "managed-unavailable",
                    "{what}"
                );
            }
            // reads continue, and enabling again settles the registry
            assert_eq!(count(&s, M), 1);
            enable(&s, &[M, T]);
            assert_eq!(managed_code(upd(&s, &insert_t)), "profile-managed-graph");
            upd(&s, "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 1 } }").unwrap();
        }
    }
}

/// Blocks each candidate in its check, after the managed-graph admission, until told.
struct Paused {
    entered: std::sync::mpsc::Sender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl crate::guard::CommitGuard for Paused {
    fn check(&self, _: &crate::guard::Candidate<'_>) -> Result<crate::guard::ValidationSummary> {
        self.entered.send(()).unwrap();
        self.release.lock().recv().unwrap();
        Ok(crate::guard::ValidationSummary::empty(
            crate::guard::GuardStatus::Passed,
            crate::guard::GuardMode::Reject,
            crate::guard::Severity::Violation,
        ))
    }

    fn describe(&self) -> String {
        "paused".into()
    }
}

/// An enablement returns only after every writer of the family that may have been
/// admitted against the previous registry has published or refused, including a
/// writer of a branch deleted while its handle is retained.
#[test]
fn enablement_waits_for_detached_writers() {
    use std::sync::mpsc;
    use std::time::Duration;
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = Arc::new(if persistent {
            Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap()
        } else {
            Store::in_memory(StoreOptions::default())
        });
        upd(&s, "INSERT DATA { <urn:a> <urn:p> 1 }").unwrap();
        s.create_branch("dev", &BranchOptions::default()).unwrap();
        let dev = s.branch("dev").unwrap().shared().unwrap();
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        dev.set_guard(Some(Arc::new(Paused {
            entered: entered_tx,
            release: Mutex::new(release_rx),
        })));
        let writer = std::thread::spawn({
            let dev = dev.clone();
            move || {
                let mut t = dev.write();
                put(&mut t, Some(M), "admitted before");
                t.commit().map(|r| r.committed)
            }
        });
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        let (deleted_tx, deleted) = mpsc::channel();
        std::thread::spawn({
            let s = s.clone();
            move || {
                let r = s.delete_branch_with(
                    "dev",
                    &crate::branch::DeleteOptions {
                        force: true,
                        reparent: false,
                        release_holds: false,
                    },
                );
                deleted_tx.send(r.is_ok()).unwrap();
            }
        });
        let deleted = deleted.recv_timeout(Duration::from_millis(500));
        let (enabled_tx, enabled) = mpsc::channel();
        let enabler = std::thread::spawn({
            let s = s.clone();
            move || {
                enable(&s, &[M]);
                enabled_tx.send(()).unwrap();
            }
        });
        // while the admitted writer is paused, enablement must not return
        let early = enabled.recv_timeout(Duration::from_millis(500)).is_ok();
        release.send(()).unwrap();
        let committed = writer.join().unwrap();
        enabler.join().unwrap();
        assert!(
            !early,
            "persistent {persistent}: enablement returned before the writer it raced (deleted: {deleted:?}, committed: {committed:?})"
        );
        // a later write of the retained handle is refused (at intern or commit)
        let after = (|| -> Result<bool> {
            let mut t = dev.write();
            let s = t.intern(&Term::NamedNode(NamedNode::new("urn:s").unwrap()))?;
            let p = t.intern(&Term::NamedNode(NamedNode::new("urn:p").unwrap()))?;
            let o = t.intern(&Term::Literal(Literal::new_simple_literal("after")))?;
            let g = t.intern(&Term::NamedNode(NamedNode::new(M).unwrap()))?;
            t.insert([s, p, o, g])?;
            t.commit().map(|r| r.committed)
        })();
        assert!(
            after.is_err(),
            "persistent {persistent}: later write of retained handle must be refused: {after:?}"
        );
    }
}

/// An owner settings file whose envelope this build does not read refuses writes even
/// when its digest matches, and enabling with such settings is refused.
#[test]
fn an_unsupported_owner_settings_version_is_not_enforced() {
    let newer: &[u8] = br#"{"format":2,"profile":1}"#;
    let other_profile: &[u8] = br#"{"format":1,"profile":2}"#;
    for bad in [newer, other_profile, b"not json".as_slice()] {
        let s = Store::in_memory(StoreOptions::default());
        assert_eq!(
            managed_code(s.enable_managed(OwnerKind::Evidence, entry(&[M], bad), bad)),
            "unsupported-profile"
        );
        let (dir, s) = setup();
        enable(&s, &[M]);
        drop(s);
        let root = dir.path().join("ds");
        std::fs::write(root.join("evidence.json"), bad).unwrap();
        let digest = crate::managed::settings_digest(bad);
        edit(&root, "managed.json", |v| {
            v["owners"]["evidence"]["settingsDigest"] = digest.into()
        });
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(count(&s, M), 1);
        assert_eq!(
            managed_code(upd(
                &s,
                "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 1 } }"
            )),
            "managed-unavailable"
        );
        assert_eq!(
            managed_code(s.managed_writer(OwnerKind::Evidence, uuid::Uuid::new_v4())),
            "managed-unavailable"
        );
        assert_eq!(
            managed_code(s.enable_managed(OwnerKind::Evidence, entry(&[M], SETTINGS), SETTINGS)),
            "managed-unavailable"
        );
    }
}

/// A registry that names an owner this build does not know cannot be copied whole,
/// since its settings file cannot be identified: backups and clones refuse it. A
/// registry of known owners that cannot be enforced is copied as it is.
#[test]
fn copies_of_unknown_owners_are_refused() {
    let (dir, s) = setup();
    enable(&s, &[M]);
    drop(s);
    let root = dir.path().join("ds");
    let good = std::fs::read(root.join("managed.json")).unwrap();
    for (name, unknown) in [
        ("unknown owner", true),
        ("newer format", true),
        ("mismatch", false),
    ] {
        std::fs::write(root.join("managed.json"), &good).unwrap();
        match name {
            "unknown owner" => {
                edit(&root, "managed.json", |v| {
                    v["owners"]["widgets"] = v["owners"]["evidence"].clone()
                });
                std::fs::write(root.join("widgets.json"), b"{}").unwrap();
            }
            "newer format" => edit(&root, "managed.json", |v| v["format"] = 3.into()),
            _ => edit(&root, "managed.json", |v| {
                v["owners"]["evidence"]["settingsDigest"] = "sha256:00".into()
            }),
        }
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        let backup = s.backup_capture(name).map(|_| ());
        let cloned = dir.path().join(format!("clone-{}", name.replace(' ', "-")));
        let clone = s.clone_to(&cloned, &Default::default()).map(|_| ());
        let memory = s
            .clone_to_memory(&Default::default(), StoreOptions::default())
            .map(|_| ());
        if unknown {
            assert_eq!(managed_code(backup), "managed-unavailable", "{name}");
            assert_eq!(managed_code(clone), "managed-unavailable", "{name}");
            assert_eq!(managed_code(memory), "managed-unavailable", "{name}");
            assert!(!cloned.exists() || std::fs::read_dir(&cloned).unwrap().next().is_none());
        } else {
            backup.unwrap();
            clone.unwrap();
            memory.unwrap();
            // the copy fails closed too
            let c = Store::open(&cloned, StoreOptions::default()).unwrap();
            assert_eq!(
                managed_code(upd(&c, "INSERT DATA { <urn:x> <urn:p> 1 }")),
                "managed-unavailable"
            );
        }
    }
}

/// A writer admitted before an enablement can still take nested family permits, such
/// as a branch table update, while the enablement waits for it: neither blocks forever.
#[test]
fn an_enablement_does_not_block_nested_family_operations() {
    use std::sync::mpsc;
    use std::time::Duration;
    let (_dir, s) = setup();
    let s = Arc::new(s);
    let dev = s.branch("dev").unwrap().shared().unwrap();
    let (waiting_tx, waiting) = mpsc::channel::<()>();
    let waiting_tx = Mutex::new(Some(waiting_tx));
    s.set_failpoint(
        "managed-barrier-waiting",
        Some(Arc::new(move |_| {
            if let Some(tx) = waiting_tx.lock().take() {
                tx.send(()).unwrap();
            }
        })),
    );
    let (held_tx, held) = mpsc::channel();
    let (go_tx, go) = mpsc::channel::<()>();
    let (done_tx, done) = mpsc::channel();
    // A: a dev transaction, then a nested family operation while it is open
    std::thread::spawn({
        let (s, dev) = (s.clone(), dev.clone());
        move || {
            let mut t = dev.write();
            put(&mut t, Some("urn:free"), "held");
            held_tx.send(()).unwrap();
            go.recv().unwrap();
            // nested family operations: a table update, branch creation and renaming,
            // and a write of another member. Deleting a branch or reading this
            // branch's own information already waits for this transaction.
            let nested = (|| {
                s.set_branch_note("main", Some("nested".into()))?;
                s.create_branch("nested", &BranchOptions::default())?;
                s.rename_branch("nested", "renamed")?;
                upd(&s, "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 9 } }")?;
                Ok::<_, Error>(())
            })();
            let committed = t.commit().map(|r| r.committed);
            done_tx.send((nested, committed)).unwrap();
        }
    });
    held.recv_timeout(Duration::from_secs(10)).unwrap();
    // B: an enablement that reaches its barrier while A's permit is held
    let (enabled_tx, enabled) = mpsc::channel();
    std::thread::spawn({
        let s = s.clone();
        move || {
            enabled_tx
                .send(
                    s.enable_managed(OwnerKind::Evidence, entry(&[M], SETTINGS), SETTINGS)
                        .map(|_| ()),
                )
                .unwrap()
        }
    });
    waiting.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(enabled.try_recv().is_err(), "the enablement waits for A");
    go_tx.send(()).unwrap();
    let (nested, committed) = done
        .recv_timeout(Duration::from_secs(10))
        .expect("the nested family operation completes while the enablement waits");
    nested.unwrap();
    assert!(committed.unwrap());
    enabled
        .recv_timeout(Duration::from_secs(10))
        .expect("the enablement returns once A is done")
        .unwrap();
    s.set_failpoint("managed-barrier-waiting", None);
    assert_eq!(
        managed_code(upd(
            &dev,
            &format!("INSERT DATA {{ GRAPH <{M}> {{ <urn:x> <urn:p> 1 }} }}")
        )),
        "profile-managed-graph"
    );
}

#[test]
fn protection_nonces_persist_while_protected_and_renew_after_a_detach() {
    let (dir, s) = setup();
    let first = enable(&s, &[M, "urn:other"]);
    let nonce = |g: &crate::managed::ManagedGraphs, iri: &str| {
        g.owners[&OwnerKind::Evidence].protections.get(iri).copied()
    };
    let m = nonce(&first, M).expect("a protected graph has a nonce");
    assert_ne!(Some(m), nonce(&first, "urn:other"));
    // enabling again keeps the nonce of a graph that stays protected
    let again = enable(&s, &[M, "urn:other"]);
    assert_eq!(nonce(&again, M), Some(m));
    // a capability reads the nonce of its own registry
    let cap = s
        .managed_writer(OwnerKind::Evidence, uuid::Uuid::new_v4())
        .unwrap();
    assert_eq!(cap.protection(M), Some(m));
    assert_eq!(cap.protection("urn:unmanaged"), None);
    // a detach drops it and protecting the graph again chooses another
    let detached = s.detach_managed(OwnerKind::Evidence, M).unwrap();
    assert_eq!(nonce(&detached, M), None);
    let renewed = enable(&s, &[M, "urn:other"]);
    let r = nonce(&renewed, M).unwrap();
    assert_ne!(r, m);
    assert_eq!(nonce(&renewed, "urn:other"), nonce(&first, "urn:other"));
    // the nonces are durable
    drop((cap, s));
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    let reopened = s.managed_graphs().unwrap().unwrap();
    assert_eq!(nonce(&reopened, M), Some(r));
}

#[test]
fn projection_only_registry_writes_format_4_upgrades_from_v1_and_works_with_history() {
    let (dir, s) = setup();
    let root = dir.path().join("ds");
    let mut settings = crate::evidence::Settings {
        enabled: true,
        source_records: vec!["urn:src".into()],
        proposals: vec!["urn:prop".into()],
        decisions: vec!["urn:dec".into()],
        supports: vec!["urn:sup".into()],
        projections: vec!["urn:proj".into()],
        ..Default::default()
    };
    settings.policies.insert(
        "main".into(),
        crate::evidence::Policy {
            version: 1,
            admitted_kinds: vec![crate::evidence::ClaimKind::Reported],
            required_scope: Vec::new(),
            conflicts: crate::evidence::ConflictMode::Refuse,
            boundary: vec!["urn:src".into(), "urn:prop".into()],
            decisions: "urn:dec".into(),
            supports: "urn:sup".into(),
            output: "urn:proj".into(),
        },
    );
    let canonical = settings.canonical(&crate::task::Control::none()).unwrap();
    let ev_settings = canonical.bytes();
    let graphs = settings.managed_graphs();
    // Start with a format-1 registry (no protections) on disk and verify clean upgrade.
    let v1_entry = OwnerEntry::for_settings(1, graphs, ev_settings);
    s.enable_managed(OwnerKind::Evidence, v1_entry.clone(), ev_settings)
        .unwrap();
    drop(s);
    let mut raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("managed.json")).unwrap()).unwrap();
    assert_eq!(raw["format"], 4);
    raw["format"] = 1.into();
    raw["owners"]["evidence"]
        .as_object_mut()
        .unwrap()
        .remove("protections");
    raw["owners"]["evidence"]
        .as_object_mut()
        .unwrap()
        .remove("projectionOnly");
    std::fs::write(
        root.join("managed.json"),
        serde_json::to_vec_pretty(&raw).unwrap(),
    )
    .unwrap();

    // Format 1 opens cleanly with empty protections and upgrades to format 4 on re-enable.
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    let loaded = s.managed_graphs().unwrap().unwrap();
    assert!(loaded.owners[&OwnerKind::Evidence].protections.is_empty());
    assert!(
        loaded.owners[&OwnerKind::Evidence]
            .projection_only
            .is_empty()
    );
    let upgraded = s
        .enable_managed(OwnerKind::Evidence, v1_entry, ev_settings)
        .unwrap();
    let ev_entry = &upgraded.owners[&OwnerKind::Evidence];
    let proj_nonce = ev_entry.protections["urn:proj"];
    let sup_nonce = ev_entry.protections["urn:sup"];
    assert!(ev_entry.projection_only.contains("urn:proj"));
    assert!(!ev_entry.projection_only.contains("urn:sup"));
    let cap = s
        .managed_writer(OwnerKind::Evidence, uuid::Uuid::new_v4())
        .unwrap();
    assert!(cap.is_projection_only("urn:proj"));
    assert_eq!(cap.protection("urn:proj"), Some(proj_nonce));
    assert_eq!(cap.record_protection("urn:proj"), None);
    assert!(!cap.is_projection_only("urn:sup"));
    assert_eq!(cap.protection("urn:sup"), Some(sup_nonce));
    assert_eq!(cap.record_protection("urn:sup"), Some(sup_nonce));
    drop((cap, s));

    let on_disk: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("managed.json")).unwrap()).unwrap();
    assert_eq!(on_disk["format"], 4);
    assert!(on_disk.get("configurationHistory").is_none());

    // Format 4 reopens cleanly on an unactivated store (reader 6).
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert_eq!(
        s.managed_graphs().unwrap().unwrap().owners[&OwnerKind::Evidence].protections["urn:proj"],
        proj_nonce
    );
    drop(s);

    // An unknown future format (format 5) on a plain store keeps reads and refuses writes
    // cleanly with managed-unavailable.
    let saved_v4 = std::fs::read(root.join("managed.json")).unwrap();
    let mut future_plain = on_disk;
    future_plain["format"] = 5.into();
    std::fs::write(
        root.join("managed.json"),
        serde_json::to_vec_pretty(&future_plain).unwrap(),
    )
    .unwrap();
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert_eq!(
        managed_code(upd(
            &s,
            "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 1 } }"
        )),
        "managed-unavailable"
    );
    drop(s);
    std::fs::write(root.join("managed.json"), saved_v4).unwrap();

    // Activating configuration history keeps format 4 with configurationHistory anchored
    // and passes both reopen and full copied configuration-history validation.
    let prep = crate::access::Preparation::new(crate::task::Control::none(), 64 << 20).unwrap();
    crate::migrate::activate_configuration_history(&root, false, &prep).unwrap();
    let activated_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("managed.json")).unwrap()).unwrap();
    assert_eq!(activated_json["format"], 4);
    assert!(activated_json.get("configurationHistory").is_some());
    crate::check::configuration_history(&root, true, &crate::task::Control::none()).unwrap();
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert_eq!(
        s.managed_graphs().unwrap().unwrap().owners[&OwnerKind::Evidence].protections["urn:proj"],
        proj_nonce
    );
    // Removing the last marked graph publishes a format-1 generation whose
    // predecessor still requires format 2. Reopen and verify the complete lineage.
    s.detach_managed(OwnerKind::Evidence, "urn:proj").unwrap();
    drop(s);
    let current: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("managed.json")).unwrap()).unwrap();
    assert_eq!(current["format"], 3);
    let lineage = &current["configurationHistory"];
    let dir = root
        .join("evidence-history")
        .join(lineage["lineageId"].as_str().unwrap())
        .join("generations");
    let generation = |digest: &serde_json::Value| -> serde_json::Value {
        let hash = digest.as_str().unwrap().strip_prefix("sha256:").unwrap();
        serde_json::from_slice(&std::fs::read(dir.join(format!("{hash}.json"))).unwrap()).unwrap()
    };
    let newest = generation(&lineage["currentGeneration"]);
    assert_eq!(newest["format"], 1);
    assert_eq!(generation(&newest["previous"])["format"], 2);
    crate::check::configuration_history(&root, true, &crate::task::Control::none()).unwrap();
    drop(Store::open(&root, StoreOptions::default()).unwrap());

    // On an activated store, an unknown future format (format 5) refuses open cleanly.
    let mut future = current;
    future["format"] = 5.into();
    std::fs::write(
        root.join("managed.json"),
        serde_json::to_vec_pretty(&future).unwrap(),
    )
    .unwrap();
    assert_eq!(
        managed_code(Store::open(&root, StoreOptions::default()).map(|_| ())),
        "evidence-unavailable"
    );
}

fn mark(s: &Store, graph: &str) -> Result<()> {
    crate::view_contract::graphs::update(s, |g| {
        g.mark(graph);
        Ok(())
    })
    .map(drop)
}

fn marks(s: &Store) -> Vec<String> {
    let marks = s.undeclassified_view_graphs().unwrap();
    marks.iter().map(|g| g.to_string()).collect()
}

/// The marks of view graphs fail closed when their recorded file is missing or is not
/// the recorded one, and nothing replaces the record with an empty one.
#[test]
fn missing_view_marks_fail_closed() {
    use crate::view_contract::graphs;
    let old = br#"{"format":1,"profile":1,"graphs":{}}"#;
    for replaced in [None, Some(&old[..])] {
        let (dir, s) = setup();
        enable(&s, &[M]);
        mark(&s, "urn:v").unwrap();
        assert_eq!(marks(&s), ["urn:v"]);
        let cap = s.backup_capture("marked").unwrap();
        assert_eq!(cap.undeclassified_view_graphs().unwrap(), ["urn:v"]);
        drop(cap);
        drop(s);
        let root = dir.path().join("ds");
        let saved = std::fs::read(root.join(graphs::FILE)).unwrap();
        match replaced {
            None => std::fs::remove_file(root.join(graphs::FILE)).unwrap(),
            Some(b) => std::fs::write(root.join(graphs::FILE), b).unwrap(),
        }
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(
            managed_code(s.undeclassified_view_graphs()),
            "managed-unavailable"
        );
        assert_eq!(managed_code(graphs::read(&s)), "managed-unavailable");
        // neither a repair nor a later change adopts the file
        assert_eq!(managed_code(graphs::repair(&s)), "managed-unavailable");
        assert_eq!(managed_code(mark(&s, "urn:w")), "managed-unavailable");
        assert_eq!(
            std::fs::read(root.join(graphs::FILE)).ok().as_deref(),
            replaced
        );
        drop(s);
        // another owner's damage leaves the marks readable
        std::fs::write(root.join(graphs::FILE), saved).unwrap();
        std::fs::remove_file(root.join("evidence.json")).unwrap();
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        assert!(s.managed_graphs().is_err());
        assert_eq!(marks(&s), ["urn:v"]);
    }
    // a dataset that never had a view graph has no marks to lose
    let (dir, s) = setup();
    enable(&s, &[M]);
    drop(s);
    let root = dir.path().join("ds");
    std::fs::remove_file(root.join("evidence.json")).unwrap();
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    assert!(s.managed_graphs().is_err());
    assert!(marks(&s).is_empty());
}

/// Marks that no registry records fail closed: after `managed.json` is lost, and after
/// it is replaced by one from before the first view graph.
#[test]
fn marks_without_their_registry_fail_closed() {
    use crate::view_contract::graphs;
    let insert = "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 1 } }";
    for older in [false, true] {
        let (dir, s) = setup();
        let root = dir.path().join("ds");
        let registry = root.join("managed.json");
        enable(&s, &[M]);
        let before = std::fs::read(&registry).unwrap();
        mark(&s, "urn:v").unwrap();
        drop(s);
        let recorded = std::fs::read(&registry).unwrap();
        if older {
            std::fs::write(&registry, before).unwrap();
        } else {
            std::fs::remove_file(&registry).unwrap();
        }
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(
            managed_code(s.undeclassified_view_graphs()),
            "managed-unavailable"
        );
        assert_eq!(managed_code(graphs::read(&s)), "managed-unavailable");
        assert_eq!(managed_code(mark(&s, "urn:w")), "managed-unavailable");
        assert_eq!(managed_code(upd(&s, insert)), "managed-unavailable");
        assert_eq!(
            managed_code(s.managed_files().map(|f| f.len())),
            "managed-unavailable",
            "a copy would lose the marks"
        );
        drop(s);
        // the registry that records the marks makes them readable again
        std::fs::write(&registry, recorded).unwrap();
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(marks(&s), ["urn:v"]);
        upd(&s, insert).unwrap();
    }
}

/// A first record of view graphs that stops before `managed.json` holds no marks, so the
/// dataset stays usable, also when the first change is a mark.
#[test]
fn an_interrupted_first_view_graph_is_not_an_orphan() {
    let insert = "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 1 } }";
    for (other, reopen) in [(false, false), (false, true), (true, false), (true, true)] {
        let what = format!("other owner {other}, reopen {reopen}");
        let (dir, mut s) = setup();
        let root = dir.path().join("ds");
        if other {
            enable(&s, &[M]);
        }
        s.set_failpoint(
            "managed-settings-written",
            Some(Arc::new(|_| panic!("interrupted"))),
        );
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mark(&s, "urn:v")));
        assert!(r.is_err(), "{what}");
        s.set_failpoint("managed-settings-written", None);
        assert!(root.join("view-graphs.json").exists(), "{what}");
        if reopen {
            drop(s);
            s = Store::open(&root, StoreOptions::default()).unwrap();
            upd(&s, insert).unwrap();
        }
        assert!(marks(&s).is_empty(), "{what}");
        mark(&s, "urn:v").unwrap();
        upd(&s, insert).unwrap();
        drop(s);
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(marks(&s), ["urn:v"], "{what}");
    }
}

/// A settings file above the size limit makes the marks unavailable, on a running store
/// whose change was interrupted and after a reopen.
#[test]
fn oversized_view_marks_are_unavailable() {
    use crate::view_contract::graphs;
    let (dir, s) = setup();
    let root = dir.path().join("ds");
    mark(&s, "urn:v").unwrap();
    s.set_failpoint(
        "managed-settings-written",
        Some(Arc::new(|_| panic!("interrupted"))),
    );
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mark(&s, "urn:w")));
    assert!(r.is_err());
    s.set_failpoint("managed-settings-written", None);
    // Windows can reserve the entire length on disk. Cross the actual size limit
    // there and keep the large sparse file on Unix to catch unbounded reads.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(root.join(graphs::FILE))
        .unwrap();
    #[cfg(windows)]
    file.set_len(crate::managed::MAX_SETTINGS_BYTES as u64 + 1)
        .unwrap();
    #[cfg(not(windows))]
    file.set_len(1 << 40).unwrap();
    drop(file);
    let refused = |s: &Store| {
        assert_eq!(
            managed_code(s.undeclassified_view_graphs()),
            "managed-unavailable"
        );
        assert_eq!(managed_code(graphs::repair(s)), "managed-unavailable");
        assert_eq!(managed_code(mark(s, "urn:y")), "managed-unavailable");
    };
    refused(&s);
    drop(s);
    refused(&Store::open(&root, StoreOptions::default()).unwrap());
}

/// A change of the view graphs that stops after its settings file is repaired on the
/// live store and after a reopen, with and without configuration history.
#[test]
fn an_interrupted_view_graph_change_is_repaired() {
    use crate::view_contract::graphs;
    let insert = "INSERT DATA { GRAPH <urn:free> { <urn:x> <urn:p> 1 } }";
    for (history, reopen) in [(false, false), (false, true), (true, false), (true, true)] {
        let what = format!("history {history}, reopen {reopen}");
        let (dir, mut s) = setup();
        let root = dir.path().join("ds");
        mark(&s, "urn:v").unwrap();
        if history {
            drop(s);
            let prep =
                crate::access::Preparation::new(crate::task::Control::none(), 64 << 20).unwrap();
            crate::migrate::activate_configuration_history(&root, false, &prep).unwrap();
            s = Store::open(&root, StoreOptions::default()).unwrap();
        }
        s.set_failpoint(
            "managed-settings-written",
            Some(Arc::new(|_| panic!("interrupted"))),
        );
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mark(&s, "urn:w")));
        assert!(r.is_err(), "{what}");
        s.set_failpoint("managed-settings-written", None);
        if reopen {
            drop(s);
            s = Store::open(&root, StoreOptions::default()).unwrap();
        }
        assert_eq!(managed_code(upd(&s, insert)), "managed-unavailable");
        assert_eq!(
            managed_code(s.undeclassified_view_graphs()),
            "managed-unavailable",
            "{what}"
        );
        graphs::repair(&s).unwrap();
        // the verified history undoes the change, and the file alone completes it
        let expected: &[&str] = if history {
            &["urn:v"]
        } else {
            &["urn:v", "urn:w"]
        };
        assert_eq!(marks(&s), expected, "{what}");
        upd(&s, insert).unwrap();
        mark(&s, "urn:y").unwrap();
        drop(s);
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(marks(&s).len(), expected.len() + 1, "{what}");
        assert!(s.managed_graphs().is_ok(), "{what}");
        drop(s);
        if history {
            crate::check::configuration_history(&root, true, &crate::task::Control::none())
                .unwrap();
        }
    }
}
