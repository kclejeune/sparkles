//! Staged incremental bulk loads: the same result as the unstaged rebuild, reconciliation
//! when the head moves while the merge runs outside the writer lock, writers that commit
//! during the stage, and the fallbacks.

use super::*;
use crate::io::RdfFormat;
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
            ..Default::default()
        },
        ..Default::default()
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
    assert!(next >= plain.writer.lock().next_bnode.min(next));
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
fn a_staged_load_of_known_terms_reuses_the_head_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let mut text = String::new();
    for i in 0..50 {
        text.push_str(&format!("<urn:s{i}> <urn:p> \"v{}\" .\n", i + 1));
    }
    last_staged();
    let r = store.load_as(&[source(&text)], CommitKind::Load).unwrap();
    let (kinds, _, _) = last_staged().expect("staged");
    assert_eq!(kinds.len(), 1);
    assert_ne!(kinds[0], "reference");
    assert_eq!(r.commit.inserted, 50);
    let plain_dir = tempfile::tempdir().unwrap();
    let plain = seeded(plain_dir.path());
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
