//! Staged incremental bulk loads: the same result as the unstaged rebuild, reconciliation
//! when the head moves while the merge runs outside the writer lock, writers that commit
//! during the stage, and the fallbacks.

use super::*;
use crate::io::RdfFormat;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Duration;

fn update(store: &Store, u: &str) {
    crate::sparql::update::update(store, u, &Default::default()).unwrap();
}

fn options() -> StoreOptions {
    StoreOptions {
        bulk_threshold: 1,
        build: crate::builder::BuildOptions {
            threads: 1,
            ..crate::store::flat_options().build
        },
        ..crate::store::flat_options()
    }
}

fn source(text: &str) -> Source {
    Source::from_bytes(text.as_bytes().to_vec(), RdfFormat::NQuads, None)
}

/// The base data, then a delta that inserts and deletes.
fn seeded(dir: &Path) -> Store {
    let store = Store::open(dir, options()).unwrap();
    let mut base = String::new();
    for i in 0..400 {
        base.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
    }
    base.push_str("<urn:gone> <urn:p> <urn:o> <urn:g> .\n");
    store.load(&[source(&base)]).unwrap();
    update(
        &store,
        "INSERT DATA { <urn:d1> <urn:p> 1 . <urn:d2> <urn:q> <urn:new> } ; DELETE DATA { GRAPH <urn:g> { <urn:gone> <urn:p> <urn:o> } }",
    );
    store
}

/// The load the tests stage: new terms, repeats, a quad the head holds in its base and
/// in its delta, the quad the delta deleted, blank nodes in two graphs, a triple term
/// with a blank node and numbers.
fn load_text() -> String {
    let mut t = String::new();
    for i in 0..300 {
        t.push_str(&format!("<urn:n{i}> <urn:p> \"w{i}\" <urn:g2> .\n"));
    }
    t.push_str("<urn:s1> <urn:p> \"v1\" .\n");
    t.push_str("<urn:s1> <urn:p> \"v1\" .\n");
    t.push_str("<urn:d1> <urn:p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n");
    t.push_str("<urn:gone> <urn:p> <urn:o> <urn:g> .\n");
    t.push_str("_:a <urn:knows> _:b .\n");
    t.push_str("_:b <urn:knows> _:a <urn:g2> .\n");
    t.push_str("_:a <urn:age> \"42\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n");
    t.push_str("<urn:r> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( _:a <urn:knows> <urn:z> )>> .\n");
    t
}

/// The store's quads as sorted N-Quads lines, blank nodes renamed in order of first
/// appearance in the sorted dump of their non-blank parts.
fn dump(store: &Store) -> Vec<String> {
    let mut out = Vec::new();
    store.dump_nquads(&mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    lines.sort_by_key(|l| blanked(l));
    let mut names: std::collections::HashMap<String, String> = Default::default();
    let mut renamed: Vec<String> = lines
        .iter()
        .map(|l| {
            let mut out = String::new();
            let mut rest = l.as_str();
            while let Some(i) = rest.find("_:") {
                out.push_str(&rest[..i]);
                let tail = &rest[i + 2..];
                let end = tail
                    .find(|c: char| !c.is_ascii_alphanumeric())
                    .unwrap_or(tail.len());
                let label = &tail[..end];
                let n = names.len();
                let name = names
                    .entry(label.to_string())
                    .or_insert_with(|| format!("_:x{n}"));
                out.push_str(name);
                rest = &tail[end..];
            }
            out.push_str(rest);
            out
        })
        .collect();
    renamed.sort();
    renamed
}

fn blanked(l: &str) -> String {
    let mut out = String::new();
    let mut rest = l;
    while let Some(i) = rest.find("_:") {
        out.push_str(&rest[..i]);
        out.push_str("_:");
        let tail = &rest[i + 2..];
        let end = tail
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn last_staged() -> Option<(Vec<&'static str>, usize, bool)> {
    staged_load::LAST_STAGED_FOR_TEST.with(|c| c.borrow_mut().take())
}

fn unstaged<R>(f: impl FnOnce() -> R) -> R {
    staged_load::STAGE_MAX_FOR_TEST.with(|c| c.set(Some(0)));
    let r = f();
    staged_load::STAGE_MAX_FOR_TEST.with(|c| c.set(None));
    r
}

fn stages(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(staged_load::STAGE_PREFIX))
        .collect()
}

fn current_generation(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

/// The dataset id of the dataset directory `dir`.
fn reopened_id(dir: &Path) -> uuid::Uuid {
    commit::read_dataset_file(dir).unwrap().expect("a dataset")
}

/// Whether `snap` holds a quad whose subject is the IRI `iri`.
fn has_subject(snap: &Snapshot, iri: &str) -> bool {
    let want = Term::NamedNode(NamedNode::new(iri).unwrap());
    let mut found = false;
    snap.for_each_quad(|q| {
        found |= snap.term(q[0]).as_ref() == Some(&want);
        Ok(())
    })
    .unwrap();
    found
}

fn generations(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("gen-"))
        .collect();
    v.sort();
    v
}

#[test]
fn bulk_blank_node_overflow_preserves_generation_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let before = store.head_commit();
    let expected = dump(&store);
    let current = current_generation(dir.path());
    let last = crate::branch::bnode_range_start(2) - 2;
    store.writer.lock().next_bnode = last;
    for tail in [
        "_:second <urn:p> <urn:o> .",
        "<urn:s> <urn:p> <urn:o> _:second .",
        "<urn:s> <urn:p> <<( _:second <urn:p> <urn:o> )>> .",
        r#"<urn:s> <urn:p> "[_:second]"^^<http://w3id.org/awslabs/neptune/SPARQL-CDTs/List> ."#,
    ] {
        // Stay above the bulk threshold and reuse the last legal id.
        let prefix = "_:first <urn:p> _:first .\n".repeat(10);
        let text = format!("{prefix}{tail}\n");
        for staged in [true, false] {
            let load = || store.load(&[source(&text)]);
            let err = if staged { load() } else { unstaged(load) }.unwrap_err();
            assert!(err.to_string().contains("blank node id overflow"), "{err}");
            assert_eq!(store.writer.lock().next_bnode, last);
            assert_eq!(store.head_commit(), before);
            assert_eq!(current_generation(dir.path()), current);
        }
    }
    store.flush_change_log().unwrap();
    drop(store);
    let reopened = Store::open(dir.path(), options()).unwrap();
    assert_eq!(reopened.head_commit(), before);
    assert_eq!(dump(&reopened), expected);
    assert!(
        reopened
            .changes(before.seq, &Default::default())
            .unwrap()
            .commits
            .is_empty()
    );
}

#[test]
fn a_staged_load_matches_the_unstaged_rebuild_and_survives_reopening() {
    let staged_dir = tempfile::tempdir().unwrap();
    let plain_dir = tempfile::tempdir().unwrap();
    let staged = seeded(staged_dir.path());
    let plain = seeded(plain_dir.path());
    last_staged();
    let a = staged
        .load_as(&[source(&load_text())], CommitKind::Load)
        .unwrap();
    let (kinds, attempt, held) = last_staged().expect("the load was staged");
    assert_eq!(attempt, 0);
    assert!(!held);
    assert!(
        kinds.iter().all(|k| *k != "reference"),
        "the merge reused the head's blocks: {kinds:?}"
    );
    let b = unstaged(|| {
        plain
            .load_as(&[source(&load_text())], CommitKind::Load)
            .unwrap()
    });
    assert!(last_staged().is_none(), "the oversized stage fell back");
    assert_eq!(a.commit.seq, b.commit.seq);
    assert_eq!(a.commit.inserted, b.commit.inserted);
    assert_eq!(a.commit.quads, b.commit.quads);
    assert!(a.commit.bulk && a.committed);
    assert_eq!(dump(&staged), dump(&plain));
    assert!(staged.snapshot().len() > 700);
    // the blank node counter moved past the staged nodes
    let next = staged.writer.lock().next_bnode;
    assert_eq!(next, plain.writer.lock().next_bnode);
    let mut txn = staged.write();
    let fresh = txn.new_bnode();
    drop(txn);
    let used = {
        let mut ids = Vec::new();
        staged
            .snapshot()
            .for_each_quad(|q| {
                ids.extend(q.iter().copied().filter(|id| id.tag() == Tag::BNode));
                Ok(())
            })
            .unwrap();
        ids
    };
    assert!(
        !used.contains(&fresh),
        "a new blank node is not a staged one"
    );
    // the published generation is durable
    let expected = dump(&staged);
    drop(staged);
    let reopened = Store::open(staged_dir.path(), options()).unwrap();
    assert_eq!(dump(&reopened), expected);
    assert_eq!(reopened.head_commit().seq, a.commit.seq);
}

#[test]
fn a_staged_load_of_known_terms_rewrites_the_head_blocks_in_part() {
    // A base with no delta: every term the load names is in the base vocabulary, so the
    // merged delta adds no terms and the partial rewrite applies.
    let dir = tempfile::tempdir().unwrap();
    let mut opts = options();
    opts.build = opts.build.with_memory_budget(1 << 30);
    let store = Store::open(dir.path(), opts).unwrap();
    let mut base = String::new();
    for i in 0..400 {
        base.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
    }
    store.load(&[source(&base)]).unwrap();
    assert!(
        store.snapshot().delta.inserts() == 0,
        "the base holds everything"
    );
    store.compaction.settings.lock().partial = Some(PartialMode::Always);
    let pool = crate::sparql::pool::QueryPool::new(2 << 30);
    store.bind_bulk_pool(&pool);
    let mut text = String::new();
    for i in 0..50 {
        text.push_str(&format!("<urn:s{i}> <urn:p> \"v{}\" .\n", i + 1));
    }
    last_staged();
    let r = store.load_as(&[source(&text)], CommitKind::Load).unwrap();
    let (kinds, _, _) = last_staged().expect("staged");
    assert_eq!(
        kinds,
        vec!["partial"],
        "the merge rewrote the touched blocks"
    );
    assert_eq!(r.commit.inserted, 50);
    assert_eq!(pool.granted(), 0);
    let plain_dir = tempfile::tempdir().unwrap();
    let plain = Store::open(plain_dir.path(), options()).unwrap();
    plain.load(&[source(&base)]).unwrap();
    unstaged(|| plain.load_as(&[source(&text)], CommitKind::Load).unwrap());
    assert_eq!(dump(&store), dump(&plain));
}

#[test]
fn a_staged_load_stages_again_when_the_head_moves_during_the_merge() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(seeded(dir.path()));
    let writer = store.clone();
    // Between the first merge and its reconciliation, a writer deletes a quad the load
    // inserts and adds a blank node; the load commits after it and keeps its quad.
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| {
        *f.borrow_mut() = Some(Box::new(move |attempt| {
            if attempt == 0 {
                update(
                    &writer,
                    "DELETE DATA { <urn:s1> <urn:p> \"v1\" } ; INSERT DATA { _:c <urn:during> 1 }",
                );
            }
        }));
    });
    last_staged();
    let r = store
        .load_as(&[source(&load_text())], CommitKind::Load)
        .unwrap();
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| f.borrow_mut().take());
    let (_, attempt, held) = last_staged().expect("staged");
    assert_eq!(attempt, 1, "the second merge published");
    assert!(!held);
    let dumped = dump(&store);
    assert!(dumped.iter().any(|l| l == "<urn:s1> <urn:p> \"v1\" ."));
    assert!(dumped.iter().any(|l| l.contains("<urn:during>")));
    // the same writes in commit order without a stage give the same state
    let plain_dir = tempfile::tempdir().unwrap();
    let plain = seeded(plain_dir.path());
    update(
        &plain,
        "DELETE DATA { <urn:s1> <urn:p> \"v1\" } ; INSERT DATA { _:c <urn:during> 1 }",
    );
    let b = unstaged(|| {
        plain
            .load_as(&[source(&load_text())], CommitKind::Load)
            .unwrap()
    });
    assert_eq!(dump(&store), dump(&plain));
    assert_eq!(r.commit.seq, b.commit.seq);
    assert_eq!(r.commit.quads, b.commit.quads);
    // nothing but the published generation and those history keeps is left
    let current = store.snapshot().generation.name.clone();
    assert!(generations(dir.path()).contains(&current));
}

#[test]
fn a_head_that_keeps_moving_gets_a_last_merge_under_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(seeded(dir.path()));
    let writer = store.clone();
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| {
        *f.borrow_mut() = Some(Box::new(move |attempt| {
            if attempt < 2 {
                update(
                    &writer,
                    &format!("INSERT DATA {{ <urn:moving{attempt}> <urn:p> {attempt} }}"),
                );
            }
            if attempt == 1 {
                // a compaction switches the head's generation too
                writer.compact().unwrap();
            }
        }));
    });
    last_staged();
    store
        .load_as(&[source(&load_text())], CommitKind::Load)
        .unwrap();
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| f.borrow_mut().take());
    let (_, attempt, held) = last_staged().expect("staged");
    assert_eq!(attempt, 2);
    assert!(held, "the last merge ran under the writer lock");
    let plain_dir = tempfile::tempdir().unwrap();
    let plain = seeded(plain_dir.path());
    update(&plain, "INSERT DATA { <urn:moving0> <urn:p> 0 }");
    update(&plain, "INSERT DATA { <urn:moving1> <urn:p> 1 }");
    unstaged(|| {
        plain
            .load_as(&[source(&load_text())], CommitKind::Load)
            .unwrap()
    });
    assert_eq!(dump(&store), dump(&plain));
}

#[test]
fn writers_and_readers_proceed_while_a_load_is_staged() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(seeded(dir.path()));
    let (paused_tx, paused_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let paused_tx = Mutex::new(Some(paused_tx));
    let go_rx = Mutex::new(go_rx);
    store.set_failpoint(
        "bulk-before-build-dir",
        Some(Arc::new(move |_: &Store| {
            if let Some(tx) = paused_tx.lock().take() {
                let _ = tx.send(());
                let _ = go_rx.lock().recv_timeout(Duration::from_secs(30));
            }
        })),
    );
    let loader = {
        let store = store.clone();
        std::thread::spawn(move || {
            store
                .load_as(&[source(&load_text())], CommitKind::Load)
                .map(|r| (r, last_staged()))
        })
    };
    paused_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the staged load reached its build");
    // The writer lock is free while the stage builds: small writes commit and readers
    // read the head.
    for i in 0..20 {
        update(
            &store,
            &format!("INSERT DATA {{ <urn:concurrent{i}> <urn:p> {i} }}"),
        );
        assert!(store.snapshot().len() >= 400);
    }
    go_tx.send(()).unwrap();
    let (receipt, staged) = loader.join().unwrap().unwrap();
    store.set_failpoint("bulk-before-build-dir", None);
    let (_, attempt, _) = staged.expect("staged");
    assert!(attempt >= 1, "the moved head was reconciled");
    assert!(receipt.committed);
    let dumped = dump(&store);
    for i in 0..20 {
        assert!(
            dumped
                .iter()
                .any(|l| l.starts_with(&format!("<urn:concurrent{i}> "))),
            "concurrent write {i} kept"
        );
    }
    assert!(dumped.iter().any(|l| l.starts_with("<urn:n299> ")));
}

#[test]
fn a_duplicate_sparql_load_commits_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    // quads the head holds already, enough of them for the bulk plan
    let text: String = (0..50)
        .map(|i| format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"))
        .collect();
    let text = text.as_str();
    let head = store.head_commit();
    let before = generations(dir.path());
    last_staged();
    let r = store
        .load_sparql(&source(text), CommitKind::Load, &Default::default(), None)
        .map_err(SparqlLoadError::into_inner)
        .unwrap();
    assert!(last_staged().is_some(), "staged");
    assert!(!r.committed);
    assert_eq!(store.head_commit(), head);
    assert_eq!(generations(dir.path()), before, "the candidate was removed");
}

#[test]
fn a_staged_load_that_fails_to_parse_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let head = store.head_commit();
    let before = dump(&store);
    let gens = generations(dir.path());
    let mut text = load_text();
    text.push_str("<urn:broken> <urn:p> .\n");
    let Err(err) = store.load_sparql(&source(&text), CommitKind::Load, &Default::default(), None)
    else {
        panic!("a malformed source fails");
    };
    assert!(
        matches!(err, SparqlLoadError::Source(_)),
        "{:?}",
        err.into_inner()
    );
    assert_eq!(store.head_commit(), head);
    assert_eq!(dump(&store), before);
    assert_eq!(generations(dir.path()), gens);
    // the writer is usable
    update(&store, "INSERT DATA { <urn:after> <urn:p> 1 }");
}

#[test]
fn a_cancelled_staged_load_leaves_no_generation() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let head = store.head_commit();
    let gens = generations(dir.path());
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = cancel.clone();
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| {
        *f.borrow_mut() = Some(Box::new(move |_| flag.store(true, Ordering::Relaxed)));
    });
    let o = crate::guard::WriteOptions {
        cancel: Some(cancel),
        ..Default::default()
    };
    let r = store.load_with(&[source(&load_text())], CommitKind::Load, &o);
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| f.borrow_mut().take());
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    assert_eq!(store.head_commit(), head);
    assert_eq!(generations(dir.path()), gens);
    update(&store, "INSERT DATA { <urn:after> <urn:p> 1 }");
}

#[test]
fn an_in_memory_store_stages_its_loads_too() {
    let staged = Store::in_memory(options());
    let plain = Store::in_memory(options());
    for s in [&staged, &plain] {
        let mut base = String::new();
        for i in 0..400 {
            base.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
        }
        s.load(&[source(&base)]).unwrap();
        update(s, "INSERT DATA { <urn:d1> <urn:p> 1 }");
    }
    last_staged();
    staged.load(&[source(&load_text())]).unwrap();
    assert!(last_staged().is_some());
    unstaged(|| plain.load(&[source(&load_text())]).unwrap());
    assert_eq!(dump(&staged), dump(&plain));
}

#[test]
fn a_generation_a_compaction_publishes_during_the_stage_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    // A compaction publishes the next generation number while the load parses: the
    // stage's head is the one before it.
    let compacted: Arc<Mutex<Option<String>>> = Default::default();
    let seen = compacted.clone();
    store.set_failpoint(
        "staged-load-parsed",
        Some(Arc::new(move |s: &Store| {
            let mut seen = seen.lock();
            if seen.is_none() {
                s.compact().unwrap();
                *seen = Some(s.snapshot().generation.name.clone());
            }
        })),
    );
    let root = dir.path().to_path_buf();
    let checked = Arc::new(AtomicBool::new(false));
    let flag = checked.clone();
    let name = compacted.clone();
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| {
        *f.borrow_mut() = Some(Box::new(move |attempt| {
            if attempt == 0 {
                // the compaction's generation is CURRENT and intact
                let name = name.lock().clone().expect("compacted");
                assert_eq!(current_generation(&root), name);
                let (_, c, _) = commit::read_gen_commit(&root.join(&name))
                    .unwrap()
                    .expect("its commit record is there");
                assert!(c.seq > 0);
                flag.store(true, Ordering::Relaxed);
            }
        }));
    });
    last_staged();
    store
        .load_as(&[source(&load_text())], CommitKind::Load)
        .unwrap();
    staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| f.borrow_mut().take());
    store.set_failpoint("staged-load-parsed", None);
    assert!(checked.load(Ordering::Relaxed));
    let (_, attempt, _) = last_staged().expect("staged");
    assert!(attempt >= 1, "the moved head was reconciled");
    let compacted = compacted.lock().clone().unwrap();
    let current = current_generation(dir.path());
    assert!(
        commit::generation_number(&current) > commit::generation_number(&compacted),
        "{current} follows {compacted}"
    );
    assert!(dir.path().join(&current).is_dir());
    assert!(
        stages(dir.path()).is_empty(),
        "no staging directory is left"
    );
    let plain_dir = tempfile::tempdir().unwrap();
    let plain = seeded(plain_dir.path());
    unstaged(|| {
        plain
            .load_as(&[source(&load_text())], CommitKind::Load)
            .unwrap()
    });
    let expected = dump(&plain);
    assert_eq!(dump(&store), expected);
    drop(store);
    let reopened = Store::open(dir.path(), options()).unwrap();
    assert_eq!(dump(&reopened), expected);
}

/// A compaction that converts the head to `partitioned` around a staged load is not
/// undone by it: the load leaves its stage and builds on the partitioned head. The
/// conversion lands before the stage captures its head, or after it parsed its sources.
#[test]
fn a_conversion_to_partitioned_during_a_staged_load_is_kept() {
    let plain_dir = tempfile::tempdir().unwrap();
    let plain = seeded(plain_dir.path());
    unstaged(|| {
        plain
            .load_as(&[source(&load_text())], CommitKind::Load)
            .unwrap()
    });
    let expected = dump(&plain);
    for point in ["staged-load-applies", "staged-load-parsed"] {
        let dir = tempfile::tempdir().unwrap();
        let store = seeded(dir.path());
        assert!(store.snapshot().generation.meta.directory.is_none());
        let converted: Arc<Mutex<Option<String>>> = Default::default();
        let seen = converted.clone();
        store.set_failpoint(
            point,
            Some(Arc::new(move |s: &Store| {
                let mut seen = seen.lock();
                if seen.is_none() {
                    s.compact_with(&CompactOptions::new().with_format6(true))
                        .unwrap();
                    assert!(s.snapshot().generation.meta.directory.is_some());
                    *seen = Some(s.snapshot().generation.name.clone());
                }
            })),
        );
        last_staged();
        store
            .load_as(&[source(&load_text())], CommitKind::Load)
            .unwrap();
        store.set_failpoint(point, None);
        assert!(last_staged().is_none(), "{point}: the stage was published");
        let converted = converted.lock().clone().expect("converted");
        let current = current_generation(dir.path());
        assert!(
            commit::generation_number(&current) > commit::generation_number(&converted),
            "{point}: {current} follows {converted}"
        );
        assert!(
            store.snapshot().generation.meta.directory.is_some(),
            "{point}: the load built a flat generation"
        );
        assert!(stages(dir.path()).is_empty(), "{point}");
        assert_eq!(dump(&store), expected, "{point}");
        drop(store);
        let reopened = Store::open(dir.path(), options()).unwrap();
        assert!(reopened.snapshot().generation.meta.directory.is_some());
        assert_eq!(dump(&reopened), expected, "{point}");
    }
}

#[test]
fn an_unfinished_stage_is_reclaimed_on_open_whatever_the_current_generation() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    // Several rebuilds put CURRENT well above the first generation numbers.
    for _ in 0..3 {
        update(&store, "INSERT DATA { <urn:more> <urn:p> 1 }");
        store.compact().unwrap();
    }
    let expected = dump(&store);
    let gens = generations(dir.path());
    drop(store);
    // what a crash during a staged build leaves: a half-written generation
    let left = dir.path().join(format!(
        "{}{}",
        staged_load::STAGE_PREFIX,
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(left.join("tmp")).unwrap();
    std::fs::write(
        left.join(staged_load::STAGE_MARKER),
        staged_load::marker_bytes(reopened_id(dir.path())),
    )
    .unwrap();
    std::fs::write(left.join("spo.idx"), vec![7u8; 64 << 10]).unwrap();
    std::fs::write(left.join("tmp/run.0"), b"scratch").unwrap();
    let reopened = Store::open(dir.path(), options()).unwrap();
    assert!(!left.exists(), "the open removed the unfinished stage");
    assert!(stages(dir.path()).is_empty());
    assert_eq!(generations(dir.path()), gens);
    assert_eq!(dump(&reopened), expected);
}

#[test]
fn a_forced_branch_deletion_during_a_stage_does_not_recreate_the_branch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let main = seeded(&root);
    let info = main
        .create_branch("dev", &crate::branch::BranchOptions::default())
        .unwrap();
    let dev = main.branch("dev").unwrap().shared().unwrap();
    // the branch's own full index, which a stage can merge into
    dev.load_as(&[source("<urn:dev> <urn:p> \"1\" .\n")], CommitKind::Load)
        .unwrap();
    dev.compact().unwrap();
    assert!(dev.snapshot().generation.link.is_none());
    let branch_dir = root.join(branching::BRANCHES_DIR).join(info.id.to_string());
    assert!(branch_dir.is_dir());
    let (paused_tx, paused_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let paused_tx = Mutex::new(Some(paused_tx));
    let go_rx = Mutex::new(go_rx);
    dev.set_failpoint(
        "staged-load-dir-created",
        Some(Arc::new(move |_: &Store| {
            if let Some(tx) = paused_tx.lock().take() {
                let _ = tx.send(());
                let _ = go_rx.lock().recv_timeout(Duration::from_secs(30));
            }
        })),
    );
    let loader = {
        let dev = dev.clone();
        std::thread::spawn(move || dev.load_as(&[source(&load_text())], CommitKind::Load))
    };
    paused_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the staged load made its build directory");
    let branches = root.join(branching::BRANCHES_DIR);
    assert_eq!(
        stages(&branches).len(),
        1,
        "the stage builds in the dataset's branches directory"
    );
    assert!(stages(&root).is_empty());
    main.delete_branch("dev", true).unwrap();
    assert!(!branch_dir.exists());
    go_tx.send(()).unwrap();
    let err = loader
        .join()
        .unwrap()
        .expect_err("a load into a deleted branch fails");
    dev.set_failpoint("staged-load-dir-created", None);
    assert_eq!(err.code(), "no-such-branch", "{err:?}");
    assert!(
        !branch_dir.exists(),
        "the resumed build never recreates the deleted branch's directory"
    );
    assert!(stages(&branches).is_empty(), "the stage was removed");
}

#[test]
fn the_quota_leaves_other_unpublished_stages_out_of_a_rebuild_check() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    store.quota.invalidate();
    let used = store.quota.used();
    store.set_quota(Some(used + (600 << 10))).unwrap();
    // another load's candidate, larger than what the quota has left
    let other = staged_load::StageDir::create(&store).unwrap();
    std::fs::write(other.path.join("spo.idx"), vec![1u8; 1 << 20]).unwrap();
    store.quota.invalidate();
    assert!(
        store.quota.used() < used + (64 << 10),
        "an unpublished stage is not dataset data"
    );
    // this load's candidate fits on its own
    let mine = dir.path().join("gen-9999");
    std::fs::create_dir(&mine).unwrap();
    std::fs::write(mine.join("spo.idx"), vec![2u8; 400 << 10]).unwrap();
    store
        .quota
        .check_rebuild(Some(store.dataset_id()), None, &mine)
        .expect("the other stage does not count against this rebuild");
    let path = other.path.clone();
    drop(other);
    assert!(!path.exists(), "a dropped stage is removed");
    std::fs::remove_dir_all(&mine).unwrap();
}

#[test]
fn a_protected_branch_refuses_a_bulk_load_before_its_source_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    store.set_branch_protected("main", true).unwrap();
    let mut text = load_text();
    text.push_str("<urn:broken> <urn:p> .\n");
    let err = store
        .load_as(&[source(&text)], CommitKind::Load)
        .expect_err("refused");
    assert_eq!(err.code(), "branch-protected", "{err:?}");
    store.set_branch_protected("main", false).unwrap();
}

#[test]
fn a_staged_load_that_cannot_publish_leaves_a_running_compaction_alone() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    // a compaction's tap, as a running compaction leaves it
    let active = Arc::new(AtomicBool::new(true));
    store.writer.lock().tap = Some(compaction::Tap {
        queued_bytes: 0,
        active: active.clone(),
        commits: Vec::new(),
    });
    let mut text = load_text();
    text.push_str("<urn:broken> <urn:p> .\n");
    store
        .load_as(&[source(&text)], CommitKind::Load)
        .expect_err("a malformed source fails");
    let mut w = store.writer.lock();
    assert!(
        w.tap
            .as_ref()
            .is_some_and(|t| Arc::ptr_eq(&t.active, &active)),
        "the compaction keeps its tap"
    );
    w.tap = None;
}

/// A small store whose loads stay transactional.
fn transactional(dir: &Path) -> Store {
    let store = Store::open(dir, crate::store::flat_options()).unwrap();
    store
        .load(&[source("<urn:seed> <urn:p> <urn:o> .\n")])
        .unwrap();
    update(&store, "INSERT DATA { <urn:seed2> <urn:p> <urn:o> }");
    store
}

#[test]
fn a_transactional_load_on_a_poisoned_store_reports_the_poisoning_before_a_parse_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = transactional(dir.path());
    store.writer.lock().poisoned = true;
    let Err(err) = store.load_sparql(
        &source("<urn:a> <urn:p> <urn:o> .\n<urn:broken> <urn:p> .\n"),
        CommitKind::Load,
        &Default::default(),
        None,
    ) else {
        panic!("the load fails");
    };
    assert!(
        matches!(err, SparqlLoadError::Store(Error::Poisoned)),
        "{:?}",
        err.into_inner()
    );
}

#[test]
fn a_refused_quad_before_a_parse_error_is_reported_as_a_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let store = transactional(dir.path());
    let head = store.head_commit();
    // the write may change the default graph only
    let o = crate::guard::WriteOptions {
        graphs: Some(Arc::new(crate::access::GraphAccess::graphs(
            crate::access::Graphs::All,
            crate::access::Graphs::Only(crate::access::GraphRule::new(["default"], &[])),
        ))),
        ..Default::default()
    };
    let Err(err) = store.load_sparql(
        &source("<urn:a> <urn:p> <urn:o> <urn:forbidden> .\n<urn:broken> <urn:p> .\n"),
        CommitKind::Load,
        &o,
        None,
    ) else {
        panic!("the load fails");
    };
    // `LOAD SILENT` silences source errors only, so the refusal stays
    let refused = matches!(err, SparqlLoadError::Store(_));
    let err = err.into_inner();
    assert!(refused, "{err:?}");
    assert_eq!(err.code(), "not-permitted", "{err:?}");
    assert_eq!(store.head_commit(), head);
    update(&store, "INSERT DATA { <urn:after> <urn:p> 1 }");
}

#[test]
fn a_transactional_load_stops_preparing_at_the_byte_cap() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        StoreOptions {
            bulk_threshold: u64::MAX,
            ..crate::store::flat_options()
        },
    )
    .unwrap();
    store
        .load(&[source("<urn:seed> <urn:p> <urn:o> .\n")])
        .unwrap();
    // one large literal, repeated: the unstaged path interns it once
    let big = "x".repeat(256 << 10);
    let mut text = String::new();
    for i in 0..100 {
        text.push_str(&format!("<urn:s{i}> <urn:p> \"{big}\" .\n"));
    }
    staged::PEAK_BYTES_FOR_TEST.with(|p| p.set(0));
    let r = store.load_as(&[source(&text)], CommitKind::Load).unwrap();
    let peak = staged::PEAK_BYTES_FOR_TEST.with(|p| p.get());
    assert!(peak > 0, "the load prepared quads");
    assert!(
        peak <= staged::MAX_STAGED_BYTES,
        "{peak} bytes prepared outside the lock"
    );
    assert!(!r.commit.bulk);
    assert_eq!(r.commit.inserted, 100);
    assert_eq!(store.snapshot().len(), 101);
}

#[test]
fn an_oversized_quad_goes_to_the_transaction_without_being_prepared() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        StoreOptions {
            bulk_threshold: u64::MAX,
            ..crate::store::flat_options()
        },
    )
    .unwrap();
    store
        .load(&[source("<urn:seed> <urn:p> <urn:o> .\n")])
        .unwrap();
    // two literals of more than half the byte cap each: the second would take the
    // prepared terms past the cap
    let big = "x".repeat(staged::MAX_STAGED_BYTES / 2 + (1 << 20));
    let text = format!(
        "<urn:small> <urn:p> <urn:o> .\n<urn:first> <urn:p> \"{big}\" .\n<urn:big> <urn:p> \"{big}y\" .\n<urn:after> <urn:p> <urn:o> .\n"
    );
    staged::PREPARED_FOR_TEST.with(|c| c.set(0));
    staged::PEAK_BYTES_FOR_TEST.with(|p| p.set(0));
    let r = store.load_as(&[source(&text)], CommitKind::Load).unwrap();
    assert_eq!(
        staged::PREPARED_FOR_TEST.with(|c| c.get()),
        2,
        "the quad past the cap and the rest were not prepared"
    );
    let peak = staged::PEAK_BYTES_FOR_TEST.with(|p| p.get());
    assert!(peak <= staged::MAX_STAGED_BYTES, "{peak}");
    assert!(!r.commit.bulk);
    assert_eq!(r.commit.inserted, 4);
    assert!(has_subject(&store.snapshot(), "urn:big"));
    assert!(has_subject(&store.snapshot(), "urn:after"));
}

#[test]
fn a_rebuild_that_failed_above_current_never_becomes_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let head = store.head_commit().seq;
    let live = current_generation(dir.path());
    drop(store);
    // What a bulk load leaves when it wrote its generation and commit.json and failed
    // before CURRENT switched to it: made in a copy of the dataset, where it succeeds.
    let copy = tempfile::tempdir().unwrap();
    compaction_tests::copy_dir(dir.path(), copy.path());
    let failed = {
        let other = Store::open(copy.path(), options()).unwrap();
        unstaged(|| {
            let mut text = String::new();
            for i in 0..300 {
                text.push_str(&format!("<urn:failed> <urn:p> \"never committed {i}\" .\n"));
            }
            let r = other.load_as(&[source(&text)], CommitKind::Load).unwrap();
            assert!(r.commit.bulk, "the load rebuilt the generation");
        });
        assert_eq!(other.head_commit().seq, head + 1);
        current_generation(copy.path())
    };
    assert!(commit::generation_number(&failed) > commit::generation_number(&live));
    let store = Store::open(dir.path(), options()).unwrap();
    compaction_tests::copy_dir(&copy.path().join(&failed), &dir.path().join(&failed));
    assert!(
        commit::read_gen_commit(&dir.path().join(&failed))
            .unwrap()
            .is_some()
    );
    // a small write commits the same sequence number, and a pin holds it
    update(&store, "INSERT DATA { <urn:real> <urn:p> \"committed\" }");
    let pinned = store.head_commit().seq;
    assert_eq!(pinned, head + 1);
    let expected = store.snapshot().len();
    store
        .create_snapshot("real", &crate::history::At::Commit(pinned), None)
        .unwrap();
    last_staged();
    store
        .load_as(&[source(&load_text())], CommitKind::Load)
        .unwrap();
    assert!(last_staged().is_some(), "the load was staged");
    let check = |store: &Store| {
        let at = crate::history::At::Snapshot("real".into());
        let (snap, _) = store.snapshot_at(&at, &Default::default()).unwrap();
        assert!(has_subject(&snap, "urn:real"), "the pin reads the commit");
        assert!(
            !has_subject(&snap, "urn:failed"),
            "the pin never reads the failed rebuild"
        );
        assert_eq!(snap.len(), expected);
    };
    check(&store);
    // a collection point keeps what the pin holds
    store.compact().unwrap();
    check(&store);
    drop(store);
    let reopened = Store::open(dir.path(), options()).unwrap();
    check(&reopened);
    reopened.compact().unwrap();
    check(&reopened);
    // no generation below CURRENT carries the failed rebuild's base
    let current = commit::generation_number(&current_generation(dir.path()));
    for name in generations(dir.path()) {
        let no = commit::generation_number(&name);
        if no == 0 || no >= current {
            continue;
        }
        if let Ok(Some((_, c, _))) = commit::read_gen_commit(&dir.path().join(&name)) {
            assert!(c.seq <= head, "{name} has base {} above the head", c.seq);
        }
    }
}

#[test]
fn only_marked_stages_of_the_dataset_are_reclaimed_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let main = seeded(&root);
    main.create_branch("dev", &crate::branch::BranchOptions::default())
        .unwrap();
    let id = main.dataset_id();
    let expected = dump(&main);
    drop(main);
    let branches = root.join(branching::BRANCHES_DIR);
    let stage = |parent: &Path, name: &str, marker: Option<Vec<u8>>| {
        let p = parent.join(name);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("spo.idx"), b"data").unwrap();
        if let Some(m) = marker {
            std::fs::write(p.join(staged_load::STAGE_MARKER), m).unwrap();
        }
        p
    };
    let uuid = || format!("{}{}", staged_load::STAGE_PREFIX, uuid::Uuid::new_v4());
    // not a stage's name, even with the marker
    let marker = staged_load::marker_bytes;
    let backup = stage(&root, ".load-stage-backup", Some(marker(id)));
    // a stage's name without the marker, or with another dataset's
    let unmarked = stage(&root, &uuid(), None);
    let foreign = stage(&root, &uuid(), Some(marker(uuid::Uuid::new_v4())));
    // a marker of a version this build does not know, and one without a version
    let newer = stage(
        &root,
        &uuid(),
        Some(format!("sparkles-load-stage 2\n{id}\n").into_bytes()),
    );
    let bare = stage(&root, &uuid(), Some(id.to_string().into_bytes()));
    // stages of this dataset, the main branch's and another branch's
    let ours = stage(&root, &uuid(), Some(marker(id)));
    let branch = stage(&branches, &uuid(), Some(marker(id)));
    let branch_backup = stage(&branches, ".load-stage-old", None);
    let reopened = Store::open(&root, options()).unwrap();
    assert!(backup.exists(), "a directory of another origin stays");
    assert!(unmarked.exists(), "an unmarked directory stays");
    assert!(foreign.exists(), "another dataset's stage stays");
    assert!(
        newer.join("spo.idx").exists(),
        "a marker of an unknown version stays"
    );
    assert!(bare.join("spo.idx").exists(), "an unversioned marker stays");
    assert!(branch_backup.exists());
    assert!(!ours.exists(), "the dataset's stage is reclaimed");
    assert!(!branch.exists(), "a branch's stage is reclaimed");
    assert_eq!(dump(&reopened), expected);
    // the branches still open and load
    let dev = reopened.branch("dev").unwrap().shared().unwrap();
    dev.load_as(&[source("<urn:dev> <urn:p> \"1\" .\n")], CommitKind::Load)
        .unwrap();
}

#[test]
fn a_stage_on_another_filesystem_falls_back_to_the_unstaged_load() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let plain_dir = tempfile::tempdir().unwrap();
    let plain = seeded(plain_dir.path());
    let before = generations(dir.path());
    staged_load::CROSS_DEVICE_FOR_TEST.with(|c| c.set(true));
    let a = store.load_as(&[source(&load_text())], CommitKind::Load);
    staged_load::CROSS_DEVICE_FOR_TEST.with(|c| c.set(false));
    let a = a.unwrap();
    let b = unstaged(|| {
        plain
            .load_as(&[source(&load_text())], CommitKind::Load)
            .unwrap()
    });
    assert_eq!(a.commit.seq, b.commit.seq);
    assert_eq!(a.commit.inserted, b.commit.inserted);
    assert_eq!(dump(&store), dump(&plain));
    assert!(stages(dir.path()).is_empty(), "the stage was removed");
    assert_ne!(generations(dir.path()), before, "the unstaged load rebuilt");
    let expected = dump(&store);
    drop(store);
    assert_eq!(dump(&Store::open(dir.path(), options()).unwrap()), expected);
}

/// The dataset id and live generation number of a seeded store.
fn live_number(store: &Store) -> u32 {
    commit::generation_number(&store.snapshot().generation.name)
}

/// A compaction that failed after it wrote its generation's `commit.json`, and released
/// the writer lock before its cleanup removed the directory and the reservation: a
/// staged load that publishes in that gap settles the reserved directory rather than
/// leaving it below CURRENT, and the directory a compaction still builds in stays.
#[test]
fn a_reserved_compaction_with_its_commit_record_never_stays_below_current() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let live = live_number(&store);
    // a whole generation of the dataset, kept for the second case
    let saved = tempfile::tempdir().unwrap();
    let live_dir = saved.path().join("gen");
    compaction_tests::copy_dir(
        &dir.path().join(&store.snapshot().generation.name),
        &live_dir,
    );
    // a compaction still building: its directory has no commit record, and stays
    let reserved = live + 1;
    let building = dir.path().join(format!("gen-{reserved:04}"));
    std::fs::create_dir_all(&building).unwrap();
    std::fs::write(building.join("compacting"), store.dataset_id().to_string()).unwrap();
    store.compaction.reserved.store(reserved, Ordering::Relaxed);
    last_staged();
    store
        .load_as(&[source(&load_text())], CommitKind::Load)
        .unwrap();
    assert!(last_staged().is_some(), "the load was staged");
    assert!(
        building.join("compacting").exists(),
        "the running build stays"
    );
    assert_eq!(live_number(&store), reserved + 1);
    store.compaction.reserved.store(0, Ordering::Relaxed);
    std::fs::remove_dir_all(&building).unwrap();
    // a failed compaction that left its commit record: a whole generation of the
    // dataset at a commit the head already passed
    let live = live_number(&store);
    let reserved = live + 1;
    let failed = dir.path().join(format!("gen-{reserved:04}"));
    compaction_tests::copy_dir(&live_dir, &failed);
    assert!(commit::read_gen_commit(&failed).unwrap().is_some());
    store.compaction.reserved.store(reserved, Ordering::Relaxed);
    update(&store, "INSERT DATA { <urn:between> <urn:p> 1 }");
    last_staged();
    store
        .load_as(
            &[source(&load_text().replace("urn:n", "urn:k"))],
            CommitKind::Load,
        )
        .unwrap();
    assert!(last_staged().is_some(), "the load was staged");
    store.compaction.reserved.store(0, Ordering::Relaxed);
    assert_eq!(live_number(&store), reserved + 1);
    assert!(
        !failed.exists(),
        "the failed compaction's generation was settled before the publication"
    );
    let expected = dump(&store);
    drop(store);
    let reopened = Store::open(dir.path(), options()).unwrap();
    assert_eq!(dump(&reopened), expected);
    assert!(
        !generations(dir.path()).contains(&format!("gen-{reserved:04}")),
        "{:?}",
        generations(dir.path())
    );
}

/// A compaction that stops after writing its commit record takes the record back
/// before it releases the writer lock, so the cleanup that runs after the lock never
/// leaves a gap in which the directory reads as a committed generation.
#[test]
fn a_failed_compaction_removes_its_commit_record_before_releasing_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let reserved = live_number(&store) + 1;
    let record = dir
        .path()
        .join(format!("gen-{reserved:04}"))
        .join("commit.json");
    let seen: Arc<Mutex<Option<(bool, bool)>>> = Default::default();
    let at_cleanup = seen.clone();
    let path = record.clone();
    store.set_failpoint(
        "compact-before-current",
        Some(Arc::new(move |_: &Store| {
            assert!(path.exists(), "the record is written before the switch");
            panic!("the switch fails");
        })),
    );
    store.set_failpoint(
        "compact-unpublished-cleanup",
        Some(Arc::new(move |s: &Store| {
            // the writer lock is released here, and the record is already gone
            let unlocked = s.writer.try_lock().is_some();
            let gone = !record.exists();
            *at_cleanup.lock() = Some((unlocked, gone));
        })),
    );
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.compact()));
    store.set_failpoint("compact-before-current", None);
    store.set_failpoint("compact-unpublished-cleanup", None);
    assert!(r.is_err(), "the compaction failed");
    let (unlocked, gone) = seen.lock().take().expect("the cleanup ran");
    assert!(
        unlocked,
        "the cleanup runs after the writer lock is released"
    );
    assert!(gone, "the commit record went before the lock was released");
    assert_eq!(store.compaction.reserved.load(Ordering::Relaxed), 0);
    store.compact().unwrap();
}

#[cfg(unix)]
#[test]
fn failed_compaction_cleanup_sync_blocks_staged_and_unstaged_switches() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let before = current_generation(dir.path());
    let name = format!("gen-{:04}", live_number(&store) + 1);
    let failed = dir.path().join(&name);
    let blocker = dir.path().join(format!("{name}.deleting"));
    std::fs::create_dir(&blocker).unwrap();
    std::fs::write(blocker.join("keep"), b"occupied").unwrap();
    let path = failed.clone();
    store.set_failpoint(
        "compact-before-current",
        Some(Arc::new(move |_| {
            crate::fsutil::FAIL_DIR_SYNC.with(|p| p.replace(Some(path.clone())));
            panic!("interrupt compaction after its record was synced");
        })),
    );
    let (ready, ready_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    store.set_failpoint(
        "compact-unpublished-cleanup",
        Some(Arc::new(move |_| {
            let _ = ready.send(());
            let _ = release_rx.lock().recv_timeout(Duration::from_secs(30));
        })),
    );
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| store.compact());
        ready_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(!failed.join("commit.json").exists());
        assert_eq!(
            store.writer.lock().pending_compaction_cleanup.as_ref(),
            Some(&failed)
        );
        let load = || store.load_as(&[source(&load_text())], CommitKind::Load);
        for result in [load(), unstaged(load)] {
            assert!(
                result.is_err(),
                "an unsettled generation blocks publication"
            );
            assert_eq!(current_generation(dir.path()), before);
        }
        drop(release);
        assert!(worker.join().is_err());
    });
    assert!(!failed.exists(), "off-lock cleanup removed the directory");
    // Its disappearance needs a durable parent sync before the name can be reused.
    crate::fsutil::FAIL_DIR_SYNC.with(|p| p.replace(Some(dir.path().to_owned())));
    let refused = unstaged(|| store.load_as(&[source(&load_text())], CommitKind::Load));
    crate::fsutil::FAIL_DIR_SYNC.with(|p| p.replace(None));
    assert!(refused.is_err());
    assert!(store.writer.lock().pending_compaction_cleanup.is_some());
    assert_eq!(current_generation(dir.path()), before);
    store
        .load_as(&[source(&load_text())], CommitKind::Load)
        .unwrap();
    assert!(store.writer.lock().pending_compaction_cleanup.is_none());
    let expected = dump(&store);
    drop(store);
    assert_eq!(dump(&Store::open(dir.path(), options()).unwrap()), expected);
}

/// A generation above CURRENT that a publication cannot move out of the way, spelled
/// with more digits than the publication's own name, refuses the publication instead
/// of being left below the new CURRENT.
#[test]
fn a_publication_that_cannot_settle_an_unpublished_generation_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let live = live_number(&store);
    let before = current_generation(dir.path());
    let reserved = live + 1;
    store.compaction.reserved.store(reserved, Ordering::Relaxed);
    let building = dir.path().join(format!("gen-{reserved:04}"));
    std::fs::create_dir(&building).unwrap();
    std::fs::write(building.join("compacting"), store.dataset_id().to_string()).unwrap();
    let alias = dir.path().join(format!("gen-{reserved:05}"));
    std::fs::create_dir_all(&alias).unwrap();
    std::fs::write(alias.join("spo.idx"), b"partial").unwrap();
    // the name it would be retired to is taken by a directory that is not empty
    let blocker = dir.path().join(format!("gen-{reserved:05}.deleting"));
    std::fs::create_dir_all(&blocker).unwrap();
    std::fs::write(blocker.join("x"), b"x").unwrap();
    last_staged();
    let err = store
        .load_as(&[source(&load_text())], CommitKind::Load)
        .expect_err("the publication is refused");
    assert!(err.to_string().contains("could not be removed"), "{err}");
    assert!(alias.join("spo.idx").exists());
    assert!(building.join("compacting").exists());
    assert_eq!(current_generation(dir.path()), before);
    assert_eq!(live_number(&store), live);
    assert!(stages(dir.path()).is_empty(), "the stage was removed");
    std::fs::remove_dir_all(&blocker).unwrap();
    store
        .load_as(&[source(&load_text())], CommitKind::Load)
        .unwrap();
    assert!(!alias.exists(), "settled once it can be");
    assert_eq!(live_number(&store), reserved + 1);
    assert!(building.join("compacting").exists());
    store.compaction.reserved.store(0, Ordering::Relaxed);
}

#[cfg(unix)]
#[test]
fn a_reserved_compaction_with_unreadable_record_metadata_refuses_a_staged_switch() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let live = live_number(&store);
    let reserved = live + 1;
    let path = dir.path().join(format!("gen-{reserved:04}"));
    // Looking up a child of this file fails with NotADirectory.
    std::fs::write(&path, b"occupied").unwrap();
    store.compaction.reserved.store(reserved, Ordering::Relaxed);
    let before = current_generation(dir.path());
    assert!(
        store
            .load_as(&[source(&load_text())], CommitKind::Load)
            .is_err()
    );
    assert_eq!(current_generation(dir.path()), before);
    assert_eq!(std::fs::read(path).unwrap(), b"occupied");
    store.compaction.reserved.store(0, Ordering::Relaxed);
}

/// A dataset whose `branches/` is a symbolic link: the open's stage reclamation never
/// follows it, and the open refuses the link.
#[cfg(unix)]
#[test]
fn stage_reclamation_never_follows_a_symlinked_branches_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let store = seeded(&root);
    let id = store.dataset_id();
    drop(store);
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let outside = elsewhere.join(format!(
        "{}{}",
        staged_load::STAGE_PREFIX,
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        outside.join(staged_load::STAGE_MARKER),
        staged_load::marker_bytes(id),
    )
    .unwrap();
    std::fs::write(outside.join("spo.idx"), b"data").unwrap();
    let branches = root.join(branching::BRANCHES_DIR);
    let _ = std::fs::remove_dir_all(&branches);
    std::os::unix::fs::symlink(&elsewhere, &branches).unwrap();
    staged_load::reclaim_stages(&root, id);
    assert!(
        outside.join("spo.idx").exists(),
        "the link was not followed"
    );
    assert!(Store::open(&root, options()).is_err());
    assert!(outside.join("spo.idx").exists());
}

/// A stage marker is read only when it is a small regular file: a symbolic link to a
/// valid marker, a FIFO and an oversized file are not markers, and their stages stay.
/// The open never blocks on the FIFO.
#[cfg(unix)]
#[test]
fn a_stage_marker_must_be_a_small_regular_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let store = seeded(&root);
    let id = store.dataset_id();
    drop(store);
    let stage = |what: &str| {
        let p = root.join(format!(
            "{}{}",
            staged_load::STAGE_PREFIX,
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("spo.idx"), what).unwrap();
        p
    };
    let valid = dir.path().join("valid-marker");
    std::fs::write(&valid, staged_load::marker_bytes(id)).unwrap();
    let linked = stage("linked");
    std::os::unix::fs::symlink(&valid, linked.join(staged_load::STAGE_MARKER)).unwrap();
    let fifo = stage("fifo");
    let c = std::ffi::CString::new(
        fifo.join(staged_load::STAGE_MARKER)
            .as_os_str()
            .as_encoded_bytes(),
    )
    .unwrap();
    // SAFETY: `c` is a NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let large = stage("large");
    let mut big = staged_load::marker_bytes(id);
    big.extend(std::iter::repeat_n(b'\n', 1 << 20));
    std::fs::write(large.join(staged_load::STAGE_MARKER), big).unwrap();
    for p in [&linked, &fifo, &large] {
        assert!(staged_load::read_marker(p).is_err(), "{}", p.display());
    }
    let ours = stage("ours");
    std::fs::write(
        ours.join(staged_load::STAGE_MARKER),
        staged_load::marker_bytes(id),
    )
    .unwrap();
    assert_eq!(staged_load::read_marker(&ours), Ok(id));
    let (tx, rx) = mpsc::channel();
    let r = root.clone();
    std::thread::spawn(move || {
        let _ = tx.send(Store::open(&r, options()).map(drop).is_ok());
    });
    assert!(
        rx.recv_timeout(Duration::from_secs(30))
            .expect("the open does not block on a FIFO marker"),
        "the open succeeds"
    );
    for p in [&linked, &fifo, &large] {
        assert!(p.join("spo.idx").exists(), "{} stays", p.display());
    }
    assert!(!ours.exists(), "the stage with a valid marker is reclaimed");
}

#[cfg(unix)]
#[test]
fn stage_swapped_for_a_symlink_after_marker_validation_cannot_redirect_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4();
    let stage = root
        .path()
        .join(format!("{}{}", STAGE_PREFIX, uuid::Uuid::new_v4()));
    std::fs::create_dir(&stage).unwrap();
    for dir in [&*stage, outside.path()] {
        std::fs::write(dir.join(STAGE_MARKER), marker_bytes(id)).unwrap();
        std::fs::write(dir.join("spo.idx"), b"keep").unwrap();
    }
    let moved = root.path().join("original");
    let target = outside.path().to_owned();
    let path = stage.clone();
    cleanup::BEFORE_CHILD.with(|hook| {
        hook.set(Some(Box::new(move || {
            std::fs::rename(&path, moved)?;
            std::os::unix::fs::symlink(target, path)
        })))
    });
    reclaim_stages(root.path(), id);
    assert_eq!(
        std::fs::read(outside.path().join("spo.idx")).unwrap(),
        b"keep"
    );
    assert!(outside.path().join(STAGE_MARKER).is_file());
    assert!(stage.is_symlink());
}

/// A stage's own marker is versioned and in place before the build writes anything,
/// and the cleanup removes it last: a removal that fails part way leaves the marker
/// with what is left, for the next open.
#[cfg(unix)]
#[test]
fn a_stage_keeps_its_marker_until_its_build_files_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let id = store.dataset_id();
    let seen: Arc<Mutex<Option<std::result::Result<uuid::Uuid, String>>>> = Default::default();
    let found = seen.clone();
    let root = dir.path().to_path_buf();
    crate::fsutil::take_dir_syncs();
    store.set_failpoint(
        "staged-load-dir-created",
        Some(Arc::new(move |_: &Store| {
            let stage = stages(&root).pop().expect("the stage exists");
            let path = root.join(&stage);
            let syncs = crate::fsutil::take_dir_syncs();
            assert!(
                syncs.windows(2).any(|pair| {
                    pair[0].0 == path
                        && pair[0].1 == [STAGE_MARKER]
                        && pair[1].0 == root
                        && pair[1].1.contains(&stage)
                }),
                "stage and parent were synced in order before the build: {syncs:?}"
            );
            *found.lock() = Some(staged_load::read_marker(&path));
        })),
    );
    store
        .load_as(&[source(&load_text())], CommitKind::Load)
        .unwrap();
    store.set_failpoint("staged-load-dir-created", None);
    assert_eq!(seen.lock().take(), Some(Ok(id)));
    // a removal that cannot finish keeps the marker
    let p = dir.path().join(format!(
        "{}{}",
        staged_load::STAGE_PREFIX,
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(p.join("locked")).unwrap();
    std::fs::write(p.join("locked/run.0"), b"scratch").unwrap();
    std::fs::write(p.join("spo.idx"), b"data").unwrap();
    std::fs::write(
        p.join(staged_load::STAGE_MARKER),
        staged_load::marker_bytes(id),
    )
    .unwrap();
    cleanup::BEFORE_CHILD.with(|hook| {
        hook.set(Some(Box::new(|| {
            Err(std::io::Error::other("injected child removal failure"))
        })))
    });
    let error = remove_stage_dir(&p, Some(id)).unwrap_err();
    assert_eq!(error.to_string(), "injected child removal failure");
    assert_eq!(read_marker(&p), Ok(id));
    assert!(p.join("locked/run.0").exists());
    remove_stage_dir(&p, Some(id)).unwrap();
    assert!(!p.exists());
}

/// A branch whose directory is on another device than `branches/` is loaded without a
/// stage, before anything is built in the wrong filesystem.
#[test]
fn a_branch_on_another_device_is_loaded_without_a_stage() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let main = seeded(&root);
    main.create_branch("dev", &crate::branch::BranchOptions::default())
        .unwrap();
    let dev = main.branch("dev").unwrap().shared().unwrap();
    dev.load_as(&[source("<urn:dev> <urn:p> \"1\" .\n")], CommitKind::Load)
        .unwrap();
    dev.compact().unwrap();
    let branches = root.join(branching::BRANCHES_DIR);
    let made: Arc<AtomicBool> = Default::default();
    let flag = made.clone();
    dev.set_failpoint(
        "staged-load-dir-created",
        Some(Arc::new(move |_: &Store| {
            flag.store(true, Ordering::Relaxed)
        })),
    );
    last_staged();
    staged_load::OTHER_DEVICE_FOR_TEST.with(|c| c.set(true));
    let r = dev.load_as(&[source(&load_text())], CommitKind::Load);
    staged_load::OTHER_DEVICE_FOR_TEST.with(|c| c.set(false));
    dev.set_failpoint("staged-load-dir-created", None);
    r.unwrap();
    assert!(last_staged().is_none(), "the load was not staged");
    assert!(!made.load(Ordering::Relaxed), "no stage was made");
    assert!(stages(&branches).is_empty());
    assert!(has_subject(&dev.snapshot(), "urn:n0"));
    // on one device, the branch's loads are staged
    dev.load_as(
        &[source(&load_text().replace("urn:n", "urn:m"))],
        CommitKind::Load,
    )
    .unwrap();
    assert!(last_staged().is_some());
}

#[test]
fn staged_bulk_load_refuses_a_full_server_pool_without_publishing() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let pool = crate::sparql::pool::QueryPool::new(256 << 20);
    store.bind_bulk_pool(&pool);
    let before = store.snapshot();
    let held = pool.work_parent().reserve(pool.capacity()).unwrap();
    let input = load_text();
    let failed = store.load(&[source(&input)]);
    assert!(
        matches!(failed, Err(Error::BudgetExceeded(_))),
        "{failed:?}"
    );
    assert_eq!(store.snapshot().commit, before.commit);
    assert_eq!(store.snapshot().generation.uid, before.generation.uid);
    drop(held);
    store.load(&[source(&input)]).unwrap();
    assert!(store.snapshot().commit > before.commit);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn bulk_release_wakes_can_reenter_after_success_and_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(seeded(dir.path()));
    let pool = crate::sparql::pool::QueryPool::new(256 << 20);
    store.bind_bulk_pool(&pool);
    for valid in [true, false] {
        let woke = Arc::new(AtomicBool::new(false));
        let ticket = pool.enter(
            pool.capacity(),
            Some({
                let store = store.clone();
                let woke = woke.clone();
                Arc::new(move || {
                    assert!(
                        store.try_lock_writer_mutex().is_some(),
                        "wake inside the writer"
                    );
                    assert_eq!(store.head_commit().seq, store.snapshot().commit);
                    woke.store(true, Ordering::Release);
                })
            }),
        );
        let mut text = load_text();
        if !valid {
            text.push_str("malformed");
        }
        unstaged(|| assert_eq!(store.load(&[source(&text)]).is_ok(), valid));
        assert!(woke.load(Ordering::Acquire));
        drop(ticket);
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn wide_delta_forks_must_fit_both_before_staging_and_on_rebase() {
    for rebase in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(seeded(dir.path()));
        let pool = crate::sparql::pool::QueryPool::new(129 << 20);
        store.bind_bulk_pool(&pool);
        let wide = "x".repeat(if rebase { 600_000 } else { 1_200_000 });
        update(
            &store,
            &format!(r#"INSERT DATA {{ <urn:wide> <urn:p> "{wide}" }}"#),
        );
        let reached = Arc::new(AtomicBool::new(false));
        staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| {
            let reached = reached.clone();
            let writer = store.clone();
            *f.borrow_mut() = Some(Box::new(move |attempt| {
                assert_eq!(attempt, 0);
                reached.store(true, Ordering::Release);
                update(&writer, "INSERT DATA { <urn:raced> <urn:p> 42 }");
            }));
        });
        last_staged();
        let input = "<urn:new> <urn:p> <urn:value> .\n".repeat(6);
        store.load(&[source(&input)]).unwrap();
        staged_load::BEFORE_RECONCILE_FOR_TEST.with(|f| f.borrow_mut().take());
        assert_eq!(reached.load(Ordering::Acquire), rebase);
        assert!(last_staged().is_none(), "the fallback must publish");
        assert!(has_subject(&store.snapshot(), "urn:new"));
        assert_eq!(has_subject(&store.snapshot(), "urn:raced"), rebase);
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn bulk_refusals_report_the_build_request_without_other_owners() {
    for capacity in [64 << 20, 256 << 20] {
        let dir = tempfile::tempdir().unwrap();
        let store = seeded(dir.path());
        let pool = crate::sparql::pool::QueryPool::new(capacity);
        store.bind_bulk_pool(&pool);
        let _held = pool.work_parent().reserve(capacity).unwrap();
        let Error::BudgetExceeded(b) = store.load(&[source(&load_text())]).unwrap_err() else {
            panic!("a builder must have a reservation")
        };
        assert_eq!(b.limit, capacity);
        assert_eq!(b.requested, 128 << 20);
        assert_eq!(b.requested > b.limit, capacity < 128 << 20);
    }
}

#[test]
fn a_large_base_remap_cannot_escape_a_tight_staging_grant() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), options()).unwrap();
    let mut base = String::new();
    for i in 0..8192 {
        base.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{i}> .\n"));
    }
    store.load(&[source(&base)]).unwrap();
    store.compaction.settings.lock().partial = Some(PartialMode::Off);
    let allowance = 32 << 10;
    assert!(store.snapshot().generation.vocab.len() * 4 > allowance);
    let pool = crate::sparql::pool::QueryPool::new((128 << 20) + allowance);
    store.bind_bulk_pool(&pool);
    last_staged();
    store
        .load(&[source(&"<urn:new> <urn:p> <urn:n> .\n".repeat(6))])
        .unwrap();
    let (kinds, _, _) = last_staged().expect("the input itself fits the staging grant");
    assert_eq!(kinds, ["streaming"]);
    assert_eq!(pool.granted(), 0);
    assert_eq!(store.snapshot().len(), 8193);
    assert!(has_subject(&store.snapshot(), "urn:new"));
}

#[test]
fn staging_prices_wide_terms_and_probes_a_duplicate_run_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let snap = store.snapshot();
    let capture = || {
        (
            snap.clone(),
            store.head_commit(),
            store.writer.lock().next_bnode,
        )
    };
    let allowance = head_bytes(&snap) + 16 * 1024;
    let wide = format!("<urn:s> <urn:p> \"{}\" .\n", "x".repeat(8192));
    assert!(
        store
            .stage_sources(&[source(&wide)], capture(), &Default::default(), allowance)
            .map_err(SparqlLoadError::into_inner)
            .unwrap()
            .is_none()
    );
    let row = "<urn:s1> <urn:p> \"v1\" .\n";
    let staged = store
        .stage_sources(
            &[source(&row.repeat(256))],
            capture(),
            &Default::default(),
            head_bytes(&snap) + (1 << 20),
        )
        .map_err(SparqlLoadError::into_inner)
        .unwrap()
        .unwrap();
    let probes = || snap.cache.hits() + snap.cache.misses();
    let before = probes();
    let (_, added) = staged.stage.delta(&|| Ok(())).unwrap();
    assert_eq!(added, 0);
    assert_eq!(probes() - before, 4);
    assert!(matches!(
        staged.stage.delta(&|| Err(Error::Cancelled)),
        Err(Error::Cancelled)
    ));
}

#[test]
fn explicit_build_memory_budget_caps_staged_load_and_merge_allowances() {
    let tight = crate::builder::BuildOptions::default().with_memory_budget(128 << 20);
    let large = crate::builder::BuildOptions::default().with_memory_budget(4 << 30);

    let tight_stage = crate::builder::staged_load_bytes_for(&tight);
    let large_stage = crate::builder::staged_load_bytes_for(&large);
    assert!(
        tight_stage > 0 && tight_stage < (64 << 20),
        "128 MiB explicit budget must cap staged_load_bytes_for proportionally, got {tight_stage}"
    );
    assert!(tight_stage < large_stage);

    let tight_merge = crate::builder::merge_memory_bytes_for(&tight);
    let large_merge = crate::builder::merge_memory_bytes_for(&large);
    assert!(
        tight_merge > 0 && tight_merge < (128 << 20),
        "128 MiB explicit budget must cap merge_memory_bytes_for proportionally, got {tight_merge}"
    );
    assert!(tight_merge < large_merge);

    let store = Store::in_memory(StoreOptions::default().with_build(tight.clone()));
    let snap = store.snapshot();
    assert!(
        stage_row_limit(&snap, &tight) < stage_row_limit(&snap, &large),
        "stage_row_limit must reflect explicit build memory_budget"
    );
    assert!(
        crate::builder::change_log_bytes_for(&tight) < crate::builder::change_log_bytes_for(&large),
        "change_log_bytes_for must reflect explicit build memory_budget"
    );
}

#[test]
fn explicit_build_memory_budget_staged_load_uses_admitted_merge() {
    let dir = tempfile::tempdir().unwrap();
    let mut opts = options();
    opts.build = opts.build.with_memory_budget(256 << 20);
    let store = Store::open(dir.path(), opts).unwrap();
    let mut base = String::new();
    for i in 0..400 {
        base.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
    }
    store.load(&[source(&base)]).unwrap();
    // A full streaming merge fits even when the partial plan would not.
    store.compaction.settings.lock().partial = Some(PartialMode::Always);
    let mut delta = String::new();
    for i in 0..20 {
        delta.push_str(&format!("<urn:s{i}> <urn:p> \"v{}\" .\n", i + 1));
    }
    last_staged();
    LAST_STAGED_BUDGET_FOR_TEST.set(None);
    store.load(&[source(&delta)]).unwrap();
    let (kinds, _, _) = last_staged().expect("expected staged load on nonempty store");
    assert_eq!(
        kinds,
        ["streaming"],
        "explicit build memory_budget should admit the streaming merge"
    );
    let (retained, builder_bytes, _) = LAST_STAGED_BUDGET_FOR_TEST
        .get()
        .expect("expected builder budget sample");
    assert!(retained > 0);
    assert!(builder_bytes >= MIN_BUILDER_BUDGET);
    assert!(
        retained + builder_bytes <= (256 << 20),
        "retained staging ({retained}) + builder ({builder_bytes}) must not exceed explicit 256 MiB budget"
    );
    assert_eq!(store.snapshot().len(), 420);
}

#[test]
fn explicit_build_memory_budget_deducts_staging_allowance_for_builder() {
    let mut base = String::new();
    for i in 0..400 {
        base.push_str(&format!("<urn:s{i}> <urn:p> \"v{i}\" .\n"));
    }
    let mut delta = String::new();
    for i in 0..20 {
        delta.push_str(&format!("<urn:s{i}> <urn:p> \"v{}\" .\n", i + 1));
    }

    // 1. 128 MiB explicit budget with an idle 256 MiB pool: staging cannot reserve
    //    headroom above the 128 MiB minimum builder plan without exceeding 128 MiB,
    //    so the load must fall back to the unstaged streaming builder.
    {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = options();
        opts.build = opts.build.with_memory_budget(128 << 20);
        let store = Store::open(dir.path(), opts).unwrap();
        store.load(&[source(&base)]).unwrap();
        let pool = crate::sparql::pool::QueryPool::new(256 << 20);
        store.bind_bulk_pool(&pool);
        last_staged();
        LAST_STAGED_BUDGET_FOR_TEST.set(None);
        store.load(&[source(&delta)]).unwrap();
        assert!(
            last_staged().is_none(),
            "128 MiB explicit budget must fall back to unstaged load rather than over-admitting staging + builder"
        );
        assert!(LAST_STAGED_BUDGET_FOR_TEST.get().is_none());
        assert_eq!(pool.granted(), 0);
        assert_eq!(store.snapshot().len(), 420);
    }

    // 2. 256 MiB explicit budget with an idle 512 MiB pool: staging and builder
    //    grants run concurrently, and their combined admission stays <= 256 MiB.
    {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = options();
        opts.build = opts.build.with_memory_budget(256 << 20);
        let store = Store::open(dir.path(), opts).unwrap();
        store.load(&[source(&base)]).unwrap();
        let pool = crate::sparql::pool::QueryPool::new(512 << 20);
        store.bind_bulk_pool(&pool);
        last_staged();
        LAST_STAGED_BUDGET_FOR_TEST.set(None);
        store.load(&[source(&delta)]).unwrap();
        let (kinds, _, _) = last_staged().expect("256 MiB budget should allow staged load");
        assert_eq!(kinds, ["streaming"]);
        let (retained, builder_bytes, peak_pool_granted) = LAST_STAGED_BUDGET_FOR_TEST
            .get()
            .expect("expected live builder budget sample");
        assert!(retained > 0);
        assert!(builder_bytes >= MIN_BUILDER_BUDGET);
        assert!(
            retained + builder_bytes <= (256 << 20),
            "retained ({retained}) + builder ({builder_bytes}) exceeded 256 MiB"
        );
        assert!(
            peak_pool_granted <= (256 << 20),
            "concurrent stage + builder pool grant ({peak_pool_granted}) exceeded explicit 256 MiB budget"
        );
        assert_eq!(pool.granted(), 0);
        assert_eq!(store.snapshot().len(), 420);
    }

    // 3. 192 MiB explicit budget with a 512 MiB pool that has 320 MiB already held
    //    (leaving exactly 192 MiB free): staged load + builder must both fit inside
    //    the 192 MiB headroom.
    {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = options();
        opts.build = opts.build.with_memory_budget(192 << 20);
        let store = Store::open(dir.path(), opts).unwrap();
        store.load(&[source(&base)]).unwrap();
        let pool = crate::sparql::pool::QueryPool::new(512 << 20);
        let held_bytes = 320 << 20;
        let _held = pool.try_grant(held_bytes).expect("reserve 320 MiB");
        store.bind_bulk_pool(&pool);
        last_staged();
        LAST_STAGED_BUDGET_FOR_TEST.set(None);
        store.load(&[source(&delta)]).unwrap();
        let (kinds, _, _) = last_staged().expect("192 MiB budget should allow staged load");
        assert_eq!(kinds, ["streaming"]);
        let (retained, builder_bytes, peak_pool_granted) = LAST_STAGED_BUDGET_FOR_TEST
            .get()
            .expect("expected live builder budget sample");
        assert!(retained > 0);
        assert!(builder_bytes >= MIN_BUILDER_BUDGET);
        assert!(retained + builder_bytes <= (192 << 20));
        assert!(
            peak_pool_granted.saturating_sub(held_bytes) <= (192 << 20),
            "concurrent stage + builder pool grant ({}) exceeded 192 MiB explicit budget",
            peak_pool_granted.saturating_sub(held_bytes)
        );
        assert_eq!(pool.granted(), held_bytes);
        assert_eq!(store.snapshot().len(), 420);
    }
}

#[test]
fn mapped_load_publishes_once_and_discards_late_failure() {
    let dir = tempfile::tempdir().unwrap();
    let mut opts = options();
    // One batch fits the file threshold. Later batches switch to direct
    // encoding and must resolve the same blank as the buffered prefix.
    opts.bulk_threshold = 512;
    opts.build.threads = 2;
    let store = Store::open(dir.path(), opts.clone()).unwrap();
    let initial = store.snapshot();
    let graph = named("urn:target");
    let quad = |i| {
        Quad::new(
            BlankNode::new("same").unwrap(),
            named("urn:p"),
            named(&format!("urn:o{i}")),
            GraphName::DefaultGraph,
        )
    };
    let fail = store.load_mapped_with(Some(&graph), &Default::default(), |emit| {
        for i in 0..5000 {
            emit(quad(i))?;
        }
        Err(Error::invalid("late mapping failure"))
    });
    assert!(matches!(fail, Err(e) if e.to_string().contains("late mapping failure")));
    assert_eq!(store.snapshot().commit, initial.commit);
    assert!(store.snapshot().is_empty());
    let (n, r) = store
        .load_mapped_with(Some(&graph), &Default::default(), |emit| {
            for i in 0..5000 {
                emit(quad(i))?;
            }
            emit(quad(0))
        })
        .unwrap();
    assert_eq!(n, 5001);
    assert_eq!(r.commit.inserted, 5000);
    assert!(initial.is_empty());
    drop(initial);
    drop(store);
    let store = Store::open(dir.path(), opts).unwrap();
    let rows = dump(&store);
    assert_eq!(rows.len(), 5000);
    assert!(
        rows.iter()
            .all(|row| row.starts_with("_:x0 ") && row.contains("<urn:target>"))
    );
}

#[test]
fn packed_wal_replay_recovers_every_permutation_before_later_changes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), options()).unwrap();
    let mut tx = store.write();
    let p = tx.intern_key(&id::iri_key("urn:p")).unwrap();
    let g = tx.intern_key(&id::iri_key("urn:g")).unwrap();
    for i in 0..4200 {
        let s = tx.intern_key(&id::iri_key(&format!("urn:s{i}"))).unwrap();
        assert!(tx.insert([s, p, Id::from_i64(i).unwrap(), g]).unwrap());
    }
    tx.commit().unwrap();
    update(
        &store,
        "DELETE DATA { GRAPH <urn:g> { <urn:s8> <urn:p> 8 } }",
    );
    let expected = store.snapshot();
    let keys = |snap: &Snapshot, p: Perm| {
        snap.delta.ins[p.index()]
            .iter()
            .copied()
            .collect::<Vec<_>>()
    };
    let before = Perm::ALL.map(|p| keys(&expected, p));
    let head = store.head_commit();
    drop(expected);
    drop(store);
    let store = Store::open(dir.path(), options()).unwrap();
    assert_eq!(store.head_commit(), head);
    let got = store.snapshot();
    assert_eq!(got.len(), 4199);
    assert_eq!(before, Perm::ALL.map(|p| keys(&got, p)));
}

#[test]
fn stage_probes_obey_two_workers_inside_larger_global_pool() {
    const CHILD: &str = "SPARKLES_STAGE_PROBE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("RAYON_NUM_THREADS", "6")
            .status()
            .unwrap();
        assert!(status.success(), "probe child failed: {status}");
        return;
    }
    assert_eq!(rayon::current_num_threads(), 6);
    let dir = tempfile::tempdir().unwrap();
    let mut opts = options();
    opts.build = opts.build.with_threads(2).with_memory_budget(1 << 30);
    let store = Store::open(dir.path(), opts).unwrap();
    let data = |p| {
        (0..1300)
            .map(|i| format!("<urn:s{i}> <urn:{p}> <urn:o{i}> .\n"))
            .collect::<String>()
    };
    store.load(&[source(&data("p"))]).unwrap();
    staged_load::PROBE_WIDTH.set(0);
    store.load(&[source(&data("q"))]).unwrap();
    assert!(last_staged().is_some());
    assert_eq!(store.snapshot().len(), 2600);
    // A pool width bound holds even when the scheduler serializes a batch.
    assert_eq!(staged_load::PROBE_WIDTH.get(), 2);
}

#[test]
fn stage_lookup_batches_keep_source_order_and_scope() {
    let dir = tempfile::tempdir().unwrap();
    let reference = tempfile::tempdir().unwrap();
    let mut opts = options();
    opts.build.threads = 2;
    opts.build = opts.build.with_memory_budget(1 << 30);
    let store = Store::open(dir.path(), opts).unwrap();
    let other = Store::open(reference.path(), options()).unwrap();
    let base = (0..600)
        .map(|i| format!("<urn:s{i}> <urn:p> <urn:o> .\n"))
        .collect::<String>();
    let input = (0..1300)
        .map(|i| format!("<urn:s{i}> <urn:q> _:a <urn:g> .\n"))
        .collect::<String>();
    for db in [&store, &other] {
        db.load(&[source(&base)]).unwrap();
        db.load(&[source(&input), source("_:a <urn:q> <urn:o> .")])
            .unwrap();
    }
    assert_eq!(dump(&store), dump(&other));
}
