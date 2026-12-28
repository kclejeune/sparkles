//! Real before-close races and source-family disposal controls.
use super::*;
use std::cell::RefCell;
thread_local! {
    static BEFORE_CLOSE: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}
pub(super) fn before_close_hook() {
    BEFORE_CLOSE.with_borrow_mut(|hook| {
        if let Some(hook) = hook {
            hook();
        }
    });
}

use crate::dataset::StoreHandle;
use std::sync::{Arc, Weak};

enum Alias {
    Store(Arc<Store>),
    StoreWeak(Weak<Store>),
    Set(Arc<crate::store::BranchSet>),
    SetWeak(Weak<crate::store::BranchSet>),
    StateWeak(Weak<crate::dataset::DatasetState>),
}
fn alias_refusal(kind: usize) {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path(), Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    ds.create_branch("child", &Default::default()).unwrap();
    let child = ds.branch("child").unwrap();
    let state = Arc::as_ptr(ds.inner_state()) as usize;
    let child_state = Arc::as_ptr(child.inner_state()) as usize;
    let child_store = match &child.state().store {
        StoreHandle::Branch(store) => store.clone(),
        StoreHandle::Own(_) => panic!("real branch must stay Branch"),
    };
    let alias = match kind {
        0 => Alias::Store(child_store.clone()),
        1 => Alias::StoreWeak(Arc::downgrade(&child_store)),
        2 => Alias::Set(ds.store().branch_set().unwrap()),
        3 => Alias::SetWeak(Arc::downgrade(&ds.store().branch_set().unwrap())),
        4 => Alias::StateWeak(Arc::downgrade(ds.inner_state())),
        _ => unreachable!(),
    };
    let root = ds.store().root().unwrap().to_path_buf();
    let id = ds.dataset_id();
    let config = std::fs::read(dir.path().join("config.json")).unwrap();
    let current = std::fs::read(root.join("CURRENT")).unwrap();
    drop(child_store);
    drop(child);
    drop(ds);
    assert!(
        matches!(cat.delete("source"), Err(Error::Conflict(_))),
        "an actual raw alias must refuse before deleting files"
    );
    assert!(matches!(
        cat.rename("source", "moved"),
        Err(Error::Conflict(_))
    ));
    assert_eq!(
        std::fs::read(dir.path().join("config.json")).unwrap(),
        config
    );
    assert_eq!(std::fs::read(root.join("CURRENT")).unwrap(), current);
    assert!(!dir.path().join("rename.json").exists());
    let restored = cat.get("source").unwrap();
    assert_eq!(Arc::as_ptr(restored.inner_state()) as usize, state);
    assert_eq!(
        Arc::as_ptr(restored.branch("child").unwrap().inner_state()) as usize,
        child_state
    );
    match &alias {
        Alias::Store(store) => assert_eq!(store.owner_dataset_id(), id),
        Alias::StoreWeak(weak) => assert_eq!(weak.upgrade().unwrap().owner_dataset_id(), id),
        Alias::Set(set) => assert!(Arc::ptr_eq(set, &restored.store().branch_set().unwrap())),
        Alias::SetWeak(weak) => assert!(Arc::ptr_eq(
            &weak.upgrade().unwrap(),
            &restored.store().branch_set().unwrap()
        )),
        Alias::StateWeak(weak) => assert!(Arc::ptr_eq(
            &weak.upgrade().unwrap(),
            restored.inner_state()
        )),
    }
    drop(restored);
    drop(alias);
    let moved = cat.rename("source", "moved").unwrap();
    assert_eq!(moved.dataset_id(), id);
    drop(moved);
    assert!(cat.delete("moved").unwrap());
    assert!(!root.exists());
}
#[test]
fn raw_member_strong_refuses_without_replacing_any_owner() {
    alias_refusal(0);
}
#[test]
fn raw_member_weak_refuses_without_replacing_any_owner() {
    alias_refusal(1);
}
#[test]
fn raw_set_strong_refuses_without_replacing_any_owner() {
    alias_refusal(2);
}
#[test]
fn raw_set_weak_refuses_without_replacing_any_owner() {
    alias_refusal(3);
}
#[test]
fn raw_state_weak_refuses_without_replacing_any_owner() {
    alias_refusal(4);
}

#[test]
fn post_preflight_raw_weak_refusal_restores_exact_state_and_files() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path(), Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    let reference = ds.state_reference();
    let pointer = Arc::as_ptr(ds.inner_state());
    let weak = Arc::new(parking_lot::Mutex::new(None));
    let copy = weak.clone();
    let config = std::fs::read(dir.path().join("config.json")).unwrap();
    drop(ds);
    BEFORE_CLOSE.with_borrow_mut(|hook| {
        *hook = Some(Box::new(move || {
            let state = reference.upgrade().unwrap();
            *copy.lock() = Some(Arc::downgrade(&state));
        }))
    });
    let result = cat.delete("source");
    BEFORE_CLOSE.with_borrow_mut(|hook| *hook = None);
    assert!(matches!(result, Err(Error::Conflict(_))));
    assert_eq!(
        std::fs::read(dir.path().join("config.json")).unwrap(),
        config
    );
    assert_eq!(
        Arc::as_ptr(&weak.lock().as_ref().unwrap().upgrade().unwrap()),
        pointer
    );
    weak.lock().take();
    assert!(cat.delete("source").unwrap());
}

#[test]
fn idle_duplicate_cache_edges_and_distinct_states_around_one_store_close() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path(), Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    ds.create_branch("child", &Default::default()).unwrap();
    let child = ds.branch("child").unwrap();
    ds.inner
        .branches
        .lock()
        .insert("duplicate".into(), child.clone());
    let store = match &child.state().store {
        StoreHandle::Branch(store) => store.clone(),
        StoreHandle::Own(_) => unreachable!(),
    };
    let other = Dataset::from_shared(store, Default::default()).unwrap();
    assert!(!Arc::ptr_eq(child.inner_state(), other.inner_state()));
    ds.inner.branches.lock().insert("other-state".into(), other);
    drop(child);
    drop(ds);
    assert!(cat.delete("source").unwrap());
}

#[test]
fn duplicate_cached_edges_do_not_hide_an_actual_external_facade_handle() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path(), Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    ds.create_branch("child", &Default::default()).unwrap();
    let child = ds.branch("child").unwrap();
    ds.inner
        .branches
        .lock()
        .insert("duplicate".into(), child.clone());
    let pointer = Arc::as_ptr(child.inner_state());
    let root = ds.store().root().unwrap().to_path_buf();
    let current = std::fs::read(root.join("CURRENT")).unwrap();
    let config = std::fs::read(dir.path().join("config.json")).unwrap();
    drop(ds);
    assert!(matches!(cat.delete("source"), Err(Error::Conflict(_))));
    assert!(matches!(
        cat.rename("source", "moved"),
        Err(Error::Conflict(_))
    ));
    assert_eq!(Arc::as_ptr(child.inner_state()), pointer);
    assert_eq!(std::fs::read(root.join("CURRENT")).unwrap(), current);
    assert_eq!(
        std::fs::read(dir.path().join("config.json")).unwrap(),
        config
    );
    child
        .update("INSERT DATA { <urn:still> <urn:p> 1 }")
        .unwrap();
    drop(child);
    assert!(cat.delete("source").unwrap());
}

#[test]
fn rename_intent_failure_reopens_without_reviving_a_closed_reference() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path(), Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    let reference = ds.state_reference();
    let id = ds.dataset_id();
    drop(ds);
    rename::FAIL_AT.set(1 << rename::FAIL_PREPARE_WRITE);
    let result = cat.rename("source", "moved");
    rename::FAIL_AT.set(0);
    assert!(result.is_err());
    assert!(reference.upgrade().is_none());
    assert!(!dir.path().join("rename.json").exists());
    let reopened = cat.get("source").unwrap();
    assert_eq!(reopened.dataset_id(), id);
    assert!(!Arc::ptr_eq(
        &reference.link,
        &reopened.state_reference().link
    ));
    assert!(cat.get("moved").is_none());
    drop(reopened);
    assert!(cat.delete("source").unwrap());
}

#[test]
fn delete_registry_failure_reopens_actual_root_without_reviving_old_links() {
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path(), Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    let reference = ds.state_reference();
    let id = ds.dataset_id();
    drop(ds);
    let path = dir.path().join("config.json");
    let config = std::fs::read(&path).unwrap();
    DELETE_FAIL.set(1 << DELETE_SAVE_BEFORE_REPLACE);
    let result = cat.delete("source");
    DELETE_FAIL.set(0);
    assert_eq!(std::fs::read(&path).unwrap(), config);
    assert!(result.is_err());
    assert!(reference.upgrade().is_none());
    let reopened = cat.get("source").unwrap();
    assert_eq!(reopened.dataset_id(), id);
    drop(reopened);
    assert!(cat.delete("source").unwrap());
}

#[test]
fn close_callbacks_run_after_entries_release_and_panic_never_reopens_old_links() {
    use crate::guard::{Candidate, CommitGuard, ValidationSummary};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct ClosingGuard {
        catalog: Catalog,
        id: Uuid,
        calls: Arc<AtomicUsize>,
        panic: bool,
    }
    impl CommitGuard for ClosingGuard {
        fn check(&self, _: &Candidate<'_>) -> crate::Result<ValidationSummary> {
            unreachable!("installed after final write")
        }
        fn describe(&self) -> String {
            "actual close ordering fault control".into()
        }
        fn close(&self, _: &crate::commit::CommitInfo, _: &crate::store::Snapshot) {
            let result = self.catalog.try_get_by_id(
                self.id,
                &crate::guard::WriteOptions {
                    no_wait: true,
                    ..Default::default()
                },
            );
            assert!(
                matches!(result, Ok(None)),
                "entries exclusion remained held during callback"
            );
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.panic {
                std::panic::panic_any("actual-close-callback-payload");
            }
        }
    }
    for panic in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let id = ds.dataset_id();
        let reference = ds.state_reference();
        let root = ds.store().root().unwrap().to_path_buf();
        ds.store().set_guard(Some(Arc::new(ClosingGuard {
            catalog: cat.clone(),
            id,
            calls: calls.clone(),
            panic,
        })));
        drop(ds);
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cat.delete("source")));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(reference.upgrade().is_none());
        if panic {
            let payload = result.unwrap_err();
            assert_eq!(
                payload.downcast_ref::<&str>(),
                Some(&"actual-close-callback-payload")
            );
            // The old registry/path remain recoverable, but the old link stays
            // terminal. A fresh real opening owns that path after full shutdown.
            let opened = Store::open(&root, Default::default()).unwrap();
            assert_eq!(opened.dataset_id(), id);
            drop(opened);
            drop(cat);
            let reopened = Catalog::open(dir.path(), Default::default()).unwrap();
            assert_eq!(reopened.get("source").unwrap().dataset_id(), id);
            assert!(reopened.delete("source").unwrap());
        } else {
            assert!(result.unwrap().unwrap());
        }
    }
}

#[cfg(feature = "failpoints")]
fn detached_refusal_callbacks_outside_entries(force_set_refusal: bool) {
    use crate::guard::{Candidate, CommitGuard, ValidationSummary};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};
    struct DetachedGuard {
        catalog: Catalog,
        id: Uuid,
        calls: Arc<AtomicUsize>,
        busy: Arc<AtomicBool>,
        found: Arc<AtomicBool>,
    }
    impl CommitGuard for DetachedGuard {
        fn check(&self, _: &Candidate<'_>) -> crate::Result<ValidationSummary> {
            unreachable!()
        }
        fn describe(&self) -> String {
            "real detached rollback callback".into()
        }
        fn close(&self, _: &crate::commit::CommitInfo, _: &crate::store::Snapshot) {
            let result = self.catalog.try_get_by_id(
                self.id,
                &crate::guard::WriteOptions {
                    no_wait: true,
                    ..Default::default()
                },
            );
            self.busy
                .store(matches!(result, Err(Error::WriterBusy)), Ordering::SeqCst);
            self.found
                .store(matches!(result, Ok(Some(_))), Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path(), Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    ds.update("INSERT DATA { <urn:original> <urn:p> 1 }")
        .unwrap();
    ds.create_branch("detached", &Default::default()).unwrap();
    let mut detached = Some(ds.store().branch("detached").unwrap().shared().unwrap());
    ds.store().delete_branch("detached", true).unwrap();
    let set_weak = force_set_refusal.then(|| Arc::downgrade(&ds.store().branch_set().unwrap()));
    let calls = Arc::new(AtomicUsize::new(0));
    let busy = Arc::new(AtomicBool::new(false));
    let found = Arc::new(AtomicBool::new(false));
    let id = ds.dataset_id();
    let pointer = Arc::as_ptr(ds.inner_state());
    let reference = ds.state_reference();
    let root = ds.store().root().unwrap().to_path_buf();
    let config = std::fs::read(dir.path().join("config.json")).unwrap();
    let current = std::fs::read(root.join("CURRENT")).unwrap();
    detached
        .as_ref()
        .unwrap()
        .set_guard(Some(Arc::new(DetachedGuard {
            catalog: cat.clone(),
            id,
            calls: calls.clone(),
            busy: busy.clone(),
            found: found.clone(),
        })));
    let (hit, ready) = mpsc::channel();
    let (resume, go) = mpsc::channel();
    let go = parking_lot::Mutex::new(go);
    ds.store().set_failpoint(
        "family-close-inventoried",
        Some(Arc::new(move |_| {
            hit.send(()).unwrap();
            go.lock().recv_timeout(Duration::from_secs(10)).unwrap();
        })),
    );
    drop(ds);
    let (done, result) = mpsc::channel();
    let worker_catalog = cat.clone();
    let worker = std::thread::spawn(move || {
        done.send(worker_catalog.delete("source")).unwrap();
    });
    let until = Instant::now() + Duration::from_secs(5);
    let mut outcome = None;
    let mut latched = false;
    while Instant::now() < until {
        if ready.try_recv().is_ok() {
            latched = true;
            drop(detached.take());
            let _ = resume.send(());
            break;
        }
        if let Ok(done) = result.try_recv() {
            outcome = Some(done);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if outcome.is_none() {
        outcome = result.recv_timeout(Duration::from_secs(5)).ok();
    }
    let _ = resume.send(());
    worker.join().unwrap();
    // The repaired conservative refusal intentionally never reaches inventory's
    // latch. Its unrelated outside owner drops only after the refusal unlocks.
    drop(detached.take());
    let outcome = outcome.expect("neither inventory progress nor completed refusal");
    assert!(
        matches!(outcome, Err(Error::Conflict(_))),
        "unmatched detached owner must refuse before inventory capture"
    );
    assert!(
        !busy.load(Ordering::SeqCst),
        "rollback ran detached callback under entries exclusion"
    );
    assert!(found.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        !latched,
        "fixed close must not acquire unmatched detached ownership"
    );
    assert_eq!(
        std::fs::read(dir.path().join("config.json")).unwrap(),
        config
    );
    assert_eq!(std::fs::read(root.join("CURRENT")).unwrap(), current);
    let restored = cat.get("source").unwrap();
    assert_eq!(restored.dataset_id(), id);
    assert_eq!(restored.len(), 1);
    assert_eq!(Arc::as_ptr(restored.inner_state()), pointer);
    assert!(Arc::ptr_eq(
        &reference.link,
        &restored.state_reference().link
    ));
    restored
        .store()
        .set_failpoint("family-close-inventoried", None);
    drop(restored);
    drop(set_weak);
    assert!(cat.delete("source").unwrap());
}

#[cfg(feature = "failpoints")]
#[test]
fn unmatched_detached_owner_refuses_then_releases_outside_entries() {
    detached_refusal_callbacks_outside_entries(false);
}

#[cfg(feature = "failpoints")]
#[test]
fn detached_rollback_callback_runs_only_after_original_entry_is_restored() {
    detached_refusal_callbacks_outside_entries(true);
}

#[test]
fn delete_sync_failure_reopens_only_the_original_dataset_and_bytes() {
    for point in [DELETE_BEFORE_MOVE, DELETE_STAGE_SYNC] {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        ds.update("INSERT DATA { <urn:retained> <urn:p> 7 }")
            .unwrap();
        let id = ds.dataset_id();
        let reference = ds.state_reference();
        let root = ds.store().root().unwrap().to_path_buf();
        let config = std::fs::read(dir.path().join("config.json")).unwrap();
        drop(ds);
        DELETE_FAIL.set(1 << point);
        let failed = cat.delete("source");
        DELETE_FAIL.set(0);
        assert!(failed.is_err());
        assert!(reference.upgrade().is_none());
        let reopened = cat.get("source").expect("original source must be reopened");
        assert_eq!(
            reopened.dataset_id(),
            id,
            "recovery fabricated a different dataset identity"
        );
        assert_eq!(reopened.len(), 1, "recovery lost original source data");
        assert_eq!(
            std::fs::read(dir.path().join("config.json")).unwrap(),
            config
        );
        drop(reopened);
        drop(cat);
        let store = Store::open(&root, Default::default()).unwrap();
        assert_eq!(store.dataset_id(), id);
        assert_eq!(store.snapshot().len(), 1);
        drop(store);
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        assert_eq!(cat.get("source").unwrap().dataset_id(), id);
        assert!(cat.delete("source").unwrap());
    }
}

#[test]
fn failed_delete_rollback_keeps_original_bytes_unavailable_without_a_new_root() {
    for point in [DELETE_ROLLBACK_MOVE, DELETE_ROLLBACK_SYNC] {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        ds.update("INSERT DATA { <urn:retained> <urn:p> 7 }")
            .unwrap();
        let id = ds.dataset_id();
        let reference = ds.state_reference();
        let root = ds.store().root().unwrap().to_path_buf();
        drop(ds);
        DELETE_FAIL.set((1 << DELETE_STAGE_SYNC) | (1 << point));
        let failed = cat.delete("source");
        DELETE_FAIL.set(0);
        let error = failed.unwrap_err().to_string();
        assert!(error.contains(&id.to_string()));
        assert!(dir.path().join("delete.json").exists());
        assert!(cat.get("source").is_none());
        assert!(reference.upgrade().is_none());
        let bytes = if point == DELETE_ROLLBACK_MOVE {
            assert!(
                !root.exists(),
                "failed rollback must not fabricate an original root"
            );
            let paths: Vec<_> = std::fs::read_dir(dir.path().join("databases"))
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| {
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(KEPT_PREFIX)
                })
                .collect();
            assert_eq!(paths.len(), 1);
            paths[0].clone()
        } else {
            assert!(root.exists());
            root.clone()
        };
        drop(cat);
        let store = Store::open(&bytes, Default::default()).unwrap();
        assert_eq!(store.dataset_id(), id);
        assert_eq!(store.snapshot().len(), 1);
        drop(store);
        if point == DELETE_ROLLBACK_MOVE {
            assert!(
                bytes
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(&format!("{KEPT_PREFIX}source-")),
                "{bytes:?}"
            );
            assert!(!root.exists());
            assert!(bytes.exists());
        }
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        assert_eq!(cat.get("source").unwrap().dataset_id(), id);
        assert!(!dir.path().join("delete.json").exists());
        assert!(cat.delete("source").unwrap());
    }
}

#[test]
fn recovery_refuses_replaced_or_missing_existing_root_without_publishing_empty_data() {
    for replace in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let id = ds.dataset_id();
        let reference = ds.state_reference();
        let root = ds.store().root().unwrap().to_path_buf();
        drop(ds);
        // Close through the real catalog boundary before changing its recovery path.
        DELETE_FAIL.set((1 << DELETE_STAGE_SYNC) | (1 << DELETE_ROLLBACK_MOVE));
        assert!(cat.delete("source").is_err());
        DELETE_FAIL.set(0);
        assert!(!root.exists());
        let replacement = replace.then(|| {
            let store = Store::open(&root, Default::default()).unwrap();
            let replacement = store.dataset_id();
            drop(store);
            replacement
        });
        let error = cat.reattach_locked("source", Some(id)).unwrap_err();
        assert!(reference.upgrade().is_none());
        assert!(cat.get("source").is_none());
        if let Some(replacement) = replacement {
            let store = Store::open(&root, Default::default()).unwrap();
            assert_eq!(store.dataset_id(), replacement);
            assert_ne!(replacement, id);
            drop(store);
        } else {
            assert!(
                !root.exists(),
                "recovery created an empty missing path: {error}"
            );
        }
    }
}

#[cfg(feature = "failpoints")]
#[test]
fn precommit_panic_restores_original_graph_before_propagation() {
    use crate::guard::{Candidate, CommitGuard, ValidationSummary};
    use std::sync::atomic::{AtomicUsize, Ordering};
    if std::env::var_os("C25_PRECOMMIT_CHILD").is_none() {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "catalog::lifecycle_tests::precommit_panic_restores_original_graph_before_propagation", "--nocapture"])
            .env("C25_PRECOMMIT_CHILD", "1").env("C25_PRECOMMIT_DIRECTORY", dir.path())
            .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        use std::io::Read;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let drain = |mut pipe: Box<dyn Read + Send>| {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).unwrap();
            bytes
        };
        let out = std::thread::spawn(move || drain(Box::new(stdout)));
        let err = std::thread::spawn(move || drain(Box::new(stderr)));
        let until = Instant::now() + Duration::from_secs(15);
        let mut timed_out = false;
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= until {
                timed_out = true;
                child.kill().unwrap();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let status = child.wait().unwrap();
        let stdout = out.join().unwrap();
        let stderr = err.join().unwrap();
        assert!(
            !timed_out && status.success(),
            "precommit child failed: {status:?}\n{}\n{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        return;
    }
    struct Guard {
        catalog: Catalog,
        id: Uuid,
        calls: Arc<AtomicUsize>,
    }
    impl CommitGuard for Guard {
        fn check(&self, _: &Candidate<'_>) -> crate::Result<ValidationSummary> {
            unreachable!()
        }
        fn describe(&self) -> String {
            "real cached detached close guard".into()
        }
        fn close(&self, _: &crate::commit::CommitInfo, _: &crate::store::Snapshot) {
            let _ = self.catalog.try_get_by_id(
                self.id,
                &crate::guard::WriteOptions {
                    no_wait: true,
                    ..Default::default()
                },
            );
            self.calls.fetch_add(1, Ordering::SeqCst);
        }
    }
    let path = std::path::PathBuf::from(std::env::var_os("C25_PRECOMMIT_DIRECTORY").unwrap());
    let cat = Catalog::open(&path, Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    ds.create_branch("child", &Default::default()).unwrap();
    let child = ds.branch("child").unwrap();
    ds.store().delete_branch("child", true).unwrap();
    let child_state = Arc::as_ptr(child.inner_state());
    let child_store = child.store() as *const crate::store::Store;
    let calls = Arc::new(AtomicUsize::new(0));
    let id = ds.dataset_id();
    let pointer = Arc::as_ptr(ds.inner_state());
    let reference = ds.state_reference();
    child.store().set_guard(Some(Arc::new(Guard {
        catalog: cat.clone(),
        id,
        calls: calls.clone(),
    })));
    ds.store().set_failpoint(
        "family-close-inventoried",
        Some(Arc::new(|_| {
            std::panic::panic_any("precommit-original-payload")
        })),
    );
    let config = std::fs::read(path.join("config.json")).unwrap();
    drop(child);
    drop(ds);
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cat.delete("source")))
        .unwrap_err();
    assert_eq!(
        failure.downcast_ref::<&str>(),
        Some(&"precommit-original-payload")
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "refused close destroyed a cached detached Store"
    );
    let restored = cat.get("source").unwrap();
    assert_eq!(Arc::as_ptr(restored.inner_state()), pointer);
    assert!(Arc::ptr_eq(
        &reference.link,
        &restored.state_reference().link
    ));
    assert_eq!(std::fs::read(path.join("config.json")).unwrap(), config);
    restored
        .store()
        .set_failpoint("family-close-inventoried", None);
    let child = restored.inner.branches.lock().get("child").unwrap().clone();
    assert_eq!(Arc::as_ptr(child.inner_state()), child_state);
    assert_eq!(child.store() as *const crate::store::Store, child_store);
    child.store().set_guard(None);
    drop(child);
    drop(restored);
    assert!(cat.delete("source").unwrap());
}

/// A close callback that panics after the runtime close commits.
struct PanickingClose;
impl crate::guard::CommitGuard for PanickingClose {
    fn check(
        &self,
        _: &crate::guard::Candidate<'_>,
    ) -> crate::Result<crate::guard::ValidationSummary> {
        unreachable!("installed after the final write")
    }
    fn describe(&self) -> String {
        "post-commit close panic".into()
    }
    fn close(&self, _: &crate::commit::CommitInfo, _: &crate::store::Snapshot) {
        std::panic::panic_any("post-commit-close-panic");
    }
}

#[test]
fn post_commit_close_panic_keeps_the_dataset_registered_across_later_saves() {
    for rename in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:p> 1 }").unwrap();
        let id = ds.dataset_id();
        ds.store().set_guard(Some(Arc::new(PanickingClose)));
        drop(ds);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if rename {
                cat.rename("source", "target").map(|_| true)
            } else {
                cat.delete("source")
            }
        }));
        let payload = result.unwrap_err();
        assert_eq!(
            payload.downcast_ref::<&str>(),
            Some(&"post-commit-close-panic")
        );
        // The catalog keeps serving, as a server does after a caught handler panic.
        assert!(cat.get("source").is_none());
        assert!(matches!(
            cat.create("source", &Default::default()),
            Err(Error::Conflict(_))
        ));
        cat.create("other", &Default::default()).unwrap();
        drop(cat);
        let reopened = Catalog::open(dir.path(), Default::default()).unwrap();
        let source = reopened
            .get("source")
            .unwrap_or_else(|| panic!("rename={rename}: dataset was unregistered"));
        assert_eq!(source.dataset_id(), id);
        assert_eq!(source.len(), 1);
        assert!(reopened.get("target").is_none());
        assert!(reopened.get("other").is_some());
    }
}

#[test]
fn refused_close_removes_the_closing_registration() {
    for rename in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        // A raw Weak alias makes the ownership proof refuse after the preflight.
        let weak = Arc::downgrade(ds.inner_state());
        drop(ds);
        let refused = if rename {
            cat.rename("source", "target").map(|_| true)
        } else {
            cat.delete("source")
        };
        assert!(
            matches!(refused, Err(Error::Conflict(_))),
            "{:?}",
            refused.err()
        );
        assert!(!cat.inner.detached.lock().contains_key("source"));
        assert!(cat.get("source").is_some());
        drop(weak);
        if rename {
            cat.rename("source", "target").unwrap();
            assert!(cat.get("target").is_some());
            assert!(cat.inner.detached.lock().is_empty());
        } else {
            assert!(cat.delete("source").unwrap());
            assert!(cat.inner.detached.lock().is_empty());
        }
        drop(cat);
        let reopened = Catalog::open(dir.path(), Default::default()).unwrap();
        assert_eq!(reopened.get("target").is_some(), rename);
        assert!(reopened.get("source").is_none());
    }
}

#[test]
fn boot_refuses_only_a_registered_root_without_directory_or_current() {
    for lose_current in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        cat.create("a", &Default::default()).unwrap();
        cat.create("b", &Default::default()).unwrap();
        drop(cat);
        let root = dir.path().join("databases").join("a");
        if lose_current {
            std::fs::remove_file(root.join("CURRENT")).unwrap();
        } else {
            std::fs::rename(&root, dir.path().join("databases/.kept-a-x")).unwrap();
        }
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        assert!(cat.get("b").is_some());
        assert!(cat.get("a").is_none());
        let refused = cat.refused();
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].0, "a");
        assert!(
            refused[0].1.contains(&root.display().to_string()),
            "{refused:?}"
        );
        assert!(matches!(
            cat.create("a", &Default::default()),
            Err(Error::Conflict(_))
        ));
        // Later saves keep the refused entry registered.
        cat.create("c", &Default::default()).unwrap();
        drop(cat);
        assert_eq!(root.exists(), lose_current, "boot must not recreate a root");
        let again = Catalog::open(dir.path(), Default::default()).unwrap();
        assert_eq!(again.refused().len(), 1);
    }
}

/// Close callbacks that manage the catalog from inside a disposal.
mod callback_management {
    use super::*;
    use crate::guard::{Candidate, CommitGuard, ValidationSummary};
    use std::sync::mpsc;
    use std::time::Duration;

    type Action = Box<dyn Fn(&Catalog) + Send + Sync>;
    struct CallbackGuard {
        catalog: Catalog,
        action: Action,
    }
    impl CommitGuard for CallbackGuard {
        fn check(&self, _: &Candidate<'_>) -> crate::Result<ValidationSummary> {
            unreachable!("installed after the final write")
        }
        fn describe(&self) -> String {
            "close callback that manages the catalog".into()
        }
        fn close(&self, _: &crate::commit::CommitInfo, _: &crate::store::Snapshot) {
            (self.action)(&self.catalog);
        }
    }
    fn install(ds: &Dataset, cat: &Catalog, action: impl Fn(&Catalog) + Send + Sync + 'static) {
        ds.store().set_guard(Some(Arc::new(CallbackGuard {
            catalog: cat.clone(),
            action: Box::new(action),
        })));
    }
    /// Run `f` on another thread so that a deadlock fails as a timeout.
    fn bounded<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("a catalog call from a close callback must not wait on its own disposal")
    }
    type Seen = Arc<parking_lot::Mutex<Option<crate::Result<()>>>>;
    fn create_other(seen: &Seen) -> impl Fn(&Catalog) + Send + Sync + 'static {
        let seen = seen.clone();
        move |c: &Catalog| {
            *seen.lock() = Some(c.create("other", &Default::default()).map(drop));
        }
    }
    fn assert_disposing(seen: &Seen) {
        let seen = seen.lock().take().expect("the close callback ran");
        assert!(
            matches!(&seen, Err(Error::Conflict(m)) if m.starts_with("catalog-disposing")),
            "{seen:?}"
        );
    }

    #[test]
    fn concurrent_branch_unloads_refuse_before_removing_the_sibling_facade() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let left = ds.create_branch("left", &Default::default()).unwrap().id;
        let right = ds.create_branch("right", &Default::default()).unwrap().id;
        let a = ds.branch("left").unwrap();
        let b = ds.branch("right").unwrap();
        let a_open = a.state().open_id;
        let b_open = b.state().open_id;
        install(&b, &cat, |cat| {
            cat.get("source").unwrap().branch("left").unwrap();
        });
        install(&a, &cat, move |cat| {
            // The second close would wait for this callback to release left.
            let owner = cat.get("source").unwrap();
            let other = std::thread::spawn(move || owner.unload_branch("right", right, b_open));
            assert!(!other.join().unwrap());
            let sibling = cat.get("source").unwrap().branch("right").unwrap();
            assert_eq!(sibling.state().open_id, b_open);
        });
        drop((a, b));
        bounded(move || {
            assert!(ds.unload_branch("left", left, a_open));
            assert!(ds.unload_branch("right", right, b_open));
            assert_ne!(
                ds.cached_branch("left").unwrap().unwrap().state().open_id,
                a_open
            );
        });
    }

    #[test]
    fn branch_close_refuses_child_delete_that_reopens_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let id = ds.create_branch("parent", &Default::default()).unwrap().id;
        let child = ds
            .create_branch(
                "child",
                &crate::branch::BranchOptions {
                    from: "parent".into(),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        ds.branch("child")
            .unwrap()
            .update("INSERT DATA { <urn:s> <urn:p> 1 }")
            .unwrap();
        drop((ds, cat));

        // Leave the advanced child cold. Its unmerged-head check needs the parent.
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.get("source").unwrap();
        let parent = ds.branch("parent").unwrap();
        let open = parent.state().open_id;
        let seen = Seen::default();
        let result = seen.clone();
        install(&parent, &cat, move |cat| {
            let owner = cat.get("source").unwrap();
            *result.lock() = Some(owner.store().delete_branch("child", false));
            assert!(matches!(owner.branch("parent"), Err(Error::Conflict(_))));
            let options = crate::guard::WriteOptions {
                deadline: Some(std::time::Instant::now() + Duration::from_secs(5)),
                ..Default::default()
            };
            assert!(matches!(
                owner.store().branch_until("parent", &options),
                Err(Error::Conflict(_))
            ));
        });
        drop(parent);
        bounded(move || {
            assert!(ds.unload_branch("parent", id, open));
            assert!(matches!(seen.lock().take(), Some(Err(Error::Conflict(_)))));
            assert_eq!(ds.store().branch_id_of("child").unwrap(), child);
            ds.store().branch("parent").unwrap();
        });
    }

    #[test]
    fn branch_close_cannot_delete_its_own_store() {
        closing_branch_delete(false);
    }

    #[test]
    fn branch_close_cannot_prune_its_own_store() {
        closing_branch_delete(true);
    }

    fn closing_branch_delete(prune: bool) {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let id = ds.create_branch("parent", &Default::default()).unwrap().id;
        if prune {
            ds.create_branch(
                "child",
                &crate::branch::BranchOptions {
                    from: "parent".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        // The parent can unload only while the child is cold.
        drop((ds, cat));
        let target = if prune { "child" } else { "parent" };
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.get("source").unwrap();
        let target_id = ds.store().branch_id_of(target).unwrap();
        let parent = ds.branch("parent").unwrap();
        let open = parent.state().open_id;
        let seen = Seen::default();
        let result = seen.clone();
        install(&parent, &cat, move |cat| {
            if prune {
                // Another thread retires the closing parent. Deleting the last
                // child on this thread would now prune that same parent.
                let owner = cat.get("source").unwrap();
                std::thread::spawn(move || {
                    owner
                        .store()
                        .delete_branch_with(
                            "parent",
                            &crate::branch::DeleteOptions {
                                force: true,
                                reparent: true,
                                ..Default::default()
                            },
                        )
                        .unwrap();
                })
                .join()
                .unwrap();
            }
            *result.lock() = Some(
                cat.get("source")
                    .unwrap()
                    .store()
                    .delete_branch(target, true),
            );
        });
        drop(parent);
        bounded(move || {
            assert!(ds.unload_branch("parent", id, open));
            assert!(matches!(seen.lock().take(), Some(Err(Error::Conflict(_)))));
            assert_eq!(ds.store().branch_id_of(target).unwrap(), target_id);
            ds.store().delete_branch(target, true).unwrap();
        });
    }

    #[test]
    fn delete_refuses_management_from_its_close_callback() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let seen = Seen::default();
        install(&ds, &cat, create_other(&seen));
        drop(ds);
        let worker = cat.clone();
        assert!(bounded(move || worker.delete("source")).unwrap());
        assert_disposing(&seen);
        assert!(cat.get("other").is_none());
        assert!(cat.get("source").is_none());
    }

    #[test]
    fn rename_refuses_management_from_its_close_callback() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let seen = Seen::default();
        install(&ds, &cat, create_other(&seen));
        drop(ds);
        let worker = cat.clone();
        bounded(move || worker.rename("source", "moved").map(drop)).unwrap();
        assert_disposing(&seen);
        assert!(cat.get("other").is_none());
        assert!(cat.get("moved").is_some());
    }

    #[cfg(feature = "backup")]
    #[test]
    fn restore_swap_refuses_management_from_its_close_callback() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let seen = Seen::default();
        install(&ds, &cat, create_other(&seen));
        drop(ds);
        let restored = dir.path().join("databases").join(".restore-source-1");
        let id = Store::open(&restored, Default::default())
            .unwrap()
            .dataset_id();
        let worker = cat.clone();
        let swapped = bounded(move || {
            super::super::swap::replace_with(
                &worker,
                "source",
                &restored,
                "1",
                false,
                Duration::from_secs(5),
            )
            .map(|ds| ds.dataset_id())
            .map_err(|e| e.to_string())
        });
        assert_eq!(swapped.unwrap(), id);
        assert_disposing(&seen);
        assert!(cat.get("other").is_none());
    }

    #[test]
    fn management_from_another_thread_waits_for_the_disposal() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = parking_lot::Mutex::new(tx);
        install(&ds, &cat, move |c| {
            let (started, waiting) = mpsc::channel();
            let other = c.clone();
            let tx = tx.lock().clone();
            std::thread::spawn(move || {
                started.send(()).unwrap();
                let _ = tx.send(other.create("other", &Default::default()).map(drop));
            });
            waiting.recv().unwrap();
            // The other thread now waits for the management lock that this
            // disposal holds.
            std::thread::sleep(Duration::from_millis(50));
        });
        drop(ds);
        let worker = cat.clone();
        assert!(bounded(move || worker.delete("source")).unwrap());
        let created = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(created.is_ok(), "{created:?}");
        assert!(cat.get("other").is_some());
    }

    #[test]
    fn deferred_management_runs_after_the_disposal_returns_its_lock() {
        for rename in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let cat = Catalog::open(dir.path(), Default::default()).unwrap();
            let ds = cat.create("source", &Default::default()).unwrap();
            let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen = gone.clone();
            install(&ds, &cat, move |c| {
                let seen = seen.clone();
                c.defer(move |c| {
                    seen.store(
                        c.get("source").is_none(),
                        std::sync::atomic::Ordering::SeqCst,
                    );
                    c.create("other", &Default::default()).unwrap();
                });
            });
            drop(ds);
            let worker = cat.clone();
            bounded(move || {
                if rename {
                    worker.rename("source", "moved").map(drop)
                } else {
                    worker.delete("source").map(drop)
                }
            })
            .unwrap();
            assert!(cat.get("other").is_some(), "rename={rename}");
            assert!(gone.load(std::sync::atomic::Ordering::SeqCst));
            drop(cat);
            let reopened = Catalog::open(dir.path(), Default::default()).unwrap();
            assert!(reopened.get("other").is_some());
            assert_eq!(reopened.get("moved").is_some(), rename);
        }
    }

    #[cfg(feature = "backup")]
    #[test]
    fn deferred_management_runs_after_a_restore_swap() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        install(&ds, &cat, |c| {
            c.defer(|c| {
                // The swap has published the restored dataset by now.
                assert!(c.get("source").is_some());
                c.create("other", &Default::default()).unwrap();
            });
        });
        drop(ds);
        let restored = dir.path().join("databases").join(".restore-source-1");
        drop(Store::open(&restored, Default::default()).unwrap());
        let worker = cat.clone();
        bounded(move || {
            super::super::swap::replace_with(
                &worker,
                "source",
                &restored,
                "1",
                false,
                Duration::from_secs(5),
            )
            .map(drop)
            .map_err(|e| e.to_string())
        })
        .unwrap();
        assert!(cat.get("other").is_some());
    }

    #[test]
    fn a_panicking_deferred_operation_does_not_stop_later_ones() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        install(&ds, &cat, |c| {
            c.defer(|_| std::panic::panic_any("deferred-op-payload"));
            c.defer(|c| {
                c.create("other", &Default::default()).unwrap();
            });
        });
        drop(ds);
        let worker = cat.clone();
        assert!(bounded(move || worker.delete("source")).unwrap());
        assert!(cat.get("other").is_some());
        assert!(cat.get("source").is_none());
    }

    #[test]
    fn deferral_outside_management_runs_at_once() {
        let cat = Catalog::memory(Default::default());
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = ran.clone();
        cat.defer(move |c| {
            let memory = CreateDataset {
                kind: DatasetKind::Memory,
                geo: None,
            };
            c.create("other", &memory).unwrap();
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        assert!(ran.load(std::sync::atomic::Ordering::SeqCst));
        assert!(cat.get("other").is_some());
    }

    #[test]
    fn a_long_deferral_chain_drains_in_constant_stack() {
        const LINKS: usize = 20_000;
        fn link(
            left: usize,
            ran: Arc<std::sync::atomic::AtomicUsize>,
        ) -> impl FnOnce(&Catalog) + Send {
            move |c: &Catalog| {
                ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if left > 0 {
                    c.defer(link(left - 1, ran));
                }
                // A management call whose guard drops inside the drain.
                c.save().unwrap();
            }
        }
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = ran.clone();
        let worker = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(move || {
                let cat = Catalog::memory(Default::default());
                let batch = cat.batch_scope();
                cat.defer(link(LINKS - 1, counted));
                drop(batch);
            })
            .unwrap();
        worker.join().unwrap();
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), LINKS);
    }

    #[test]
    fn a_panic_payload_whose_destructor_panics_stays_contained() {
        struct Bomb;
        impl Drop for Bomb {
            fn drop(&mut self) {
                panic!("payload destructor");
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        install(&ds, &cat, |c| {
            c.defer(|_| std::panic::panic_any(Bomb));
            c.defer(|c| {
                c.create("other", &Default::default()).unwrap();
            });
        });
        drop(ds);
        let worker = cat.clone();
        assert!(bounded(move || worker.delete("source")).unwrap());
        assert!(cat.get("other").is_some());
    }

    /// A reservation that a close callback uses once.
    fn take_once(r: Reservation) -> impl Fn() -> Option<Reservation> + Send + Sync + 'static {
        let slot = parking_lot::Mutex::new(Some(r));
        move || slot.lock().take()
    }

    #[test]
    fn a_refused_reserved_clone_publishes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        cat.create("src", &Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let reservation = take_once(cat.reserve("copy", ReservationKind::Clone, "t").unwrap());
        let seen = Seen::default();
        let s = seen.clone();
        install(&ds, &cat, move |c| {
            let r = reservation().expect("one close");
            *s.lock() = Some(
                c.clone_reserved("src", r, &Default::default(), &Default::default())
                    .map(drop),
            );
        });
        drop(ds);
        let worker = cat.clone();
        assert!(bounded(move || worker.delete("source")).unwrap());
        assert_disposing(&seen);
        let databases = dir.path().join("databases");
        assert!(!databases.join("copy").exists());
        assert!(
            std::fs::read_dir(&databases).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".clone-")),
            "no staged copy remains"
        );
        assert!(cat.reserved_by("copy").is_none());
        cat.clone_dataset("src", "copy", &Default::default(), &Default::default())
            .unwrap();
    }

    #[cfg(feature = "backup")]
    #[test]
    fn a_refused_restore_publication_keeps_its_staging_directory() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let staged = dir.path().join("databases").join(".restore-x-1");
        let id = Store::open(&staged, Default::default())
            .unwrap()
            .dataset_id();
        let reservation = take_once(cat.reserve("x", ReservationKind::Restore, "1").unwrap());
        let seen = Seen::default();
        let s = seen.clone();
        let path = staged.clone();
        install(&ds, &cat, move |c| {
            let r = reservation().expect("one close");
            *s.lock() = Some(c.publish_restored(r, &path).map(drop));
        });
        drop(ds);
        let worker = cat.clone();
        assert!(bounded(move || worker.delete("source")).unwrap());
        let seen = seen.lock().take().expect("the close callback ran");
        assert!(
            matches!(&seen, Err(Error::Conflict(m)) if m.contains("catalog-disposing")),
            "{seen:?}"
        );
        assert!(
            staged.join("CURRENT").exists(),
            "the staging directory stays"
        );
        assert!(!dir.path().join("databases").join("x").exists());
        assert!(cat.reserved_by("x").is_none());
        let r = cat.reserve("x", ReservationKind::Restore, "2").unwrap();
        assert_eq!(cat.publish_restored(r, &staged).unwrap().dataset_id(), id);
    }

    #[test]
    fn deferrals_made_while_an_unwound_queue_is_discarded_are_discarded_too() {
        /// Defers an operation that holds the catalog when it is dropped.
        struct DefersOnDrop(Catalog);
        impl Drop for DefersOnDrop {
            fn drop(&mut self) {
                let held = self.0.clone();
                self.0.defer(move |_| drop(held));
            }
        }
        let cat = Catalog::memory(Default::default());
        let weak = Arc::downgrade(&cat.inner);
        let capture = DefersOnDrop(cat.clone());
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _batch = cat.batch_scope();
            cat.defer(move |_| drop(capture));
            std::panic::panic_any("management call unwinds");
        }));
        assert!(unwound.is_err());
        assert!(
            cat.inner.manage.deferred.lock().is_empty(),
            "no deferral is stranded"
        );
        drop(cat);
        assert!(
            weak.upgrade().is_none(),
            "the catalog is not retained by its own queue"
        );
    }

    /// Run this test binary's `test` alone in a child with `CALLBACK_CHILD` set, and
    /// return its output. A child that aborts or runs past `limit` fails the test.
    fn run_child(test: &str, limit: Duration) -> String {
        use std::io::Read;
        use std::process::{Command, Stdio};
        let path = format!("catalog::lifecycle_tests::callback_management::{test}");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &path, "--nocapture", "--test-threads=1"])
            .env("CALLBACK_CHILD", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let drain = |mut pipe: Box<dyn Read + Send>| {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).unwrap();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let out = std::thread::spawn(move || drain(Box::new(stdout)));
        let err = std::thread::spawn(move || drain(Box::new(stderr)));
        let until = std::time::Instant::now() + limit;
        let mut timed_out = false;
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= until {
                timed_out = true;
                child.kill().unwrap();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let status = child.wait().unwrap();
        let (out, err) = (out.join().unwrap(), err.join().unwrap());
        assert!(
            !timed_out && status.success(),
            "child {test} failed (timed out: {timed_out}): {status:?}\n{out}\n{err}"
        );
        out
    }
    fn in_child() -> bool {
        std::env::var_os("CALLBACK_CHILD").is_some()
    }

    #[test]
    fn a_second_generation_destructor_panic_during_an_unwind_reaches_the_caller() {
        if !in_child() {
            let out = run_child(
                "a_second_generation_destructor_panic_during_an_unwind_reaches_the_caller",
                Duration::from_secs(30),
            );
            assert!(out.contains("CHILD-RETURNED"), "{out}");
            return;
        }
        struct PanicsOnDrop;
        impl Drop for PanicsOnDrop {
            fn drop(&mut self) {
                panic!("second-generation destructor");
            }
        }
        /// Defers a closure that holds a `PanicsOnDrop` when it is dropped.
        struct DefersAPanic(Catalog);
        impl Drop for DefersAPanic {
            fn drop(&mut self) {
                let bomb = PanicsOnDrop;
                self.0.defer(move |_| drop(bomb));
            }
        }
        let cat = Catalog::memory(Default::default());
        let capture = DefersAPanic(cat.clone());
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _batch = cat.batch_scope();
            cat.defer(move |_| drop(capture));
            std::panic::panic_any("management call unwinds");
        }));
        assert!(unwound.is_err());
        assert!(cat.inner.manage.deferred.lock().is_empty());
        println!("CHILD-RETURNED");
    }

    #[test]
    fn a_self_replenishing_destructor_chain_stops_after_its_bound() {
        if !in_child() {
            let out = run_child(
                "a_self_replenishing_destructor_chain_stops_after_its_bound",
                Duration::from_secs(30),
            );
            assert!(out.contains("CHILD-RETURNED"), "{out}");
            return;
        }
        use std::sync::atomic::{AtomicUsize, Ordering};
        /// Defers a closure that holds another `Replenishes` when it is dropped.
        struct Replenishes(Catalog, Arc<AtomicUsize>);
        impl Drop for Replenishes {
            fn drop(&mut self) {
                self.1.fetch_add(1, Ordering::SeqCst);
                let next = Replenishes(self.0.clone(), self.1.clone());
                self.0.defer(move |_| drop(next));
            }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        let cat = Catalog::memory(Default::default());
        let capture = Replenishes(cat.clone(), drops.clone());
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _batch = cat.batch_scope();
            cat.defer(move |_| drop(capture));
            std::panic::panic_any("management call unwinds");
        }));
        assert!(unwound.is_err());
        assert!(cat.inner.manage.deferred.lock().is_empty());
        assert_eq!(
            drops.load(Ordering::SeqCst),
            super::super::gate::UNWIND_DISCARD_GENERATIONS
        );
        assert_eq!(super::super::gate::UNWIND_LEAKED.load(Ordering::SeqCst), 1);
        println!("CHILD-RETURNED");
    }

    #[test]
    fn startup_opening_and_expected_names_survive_a_refused_callback_call() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        cat.create("source", &Default::default()).unwrap();
        cat.create("pending", &Default::default()).unwrap();
        drop(cat);
        let (cat, waiting) = Catalog::open_deferred(dir.path(), Default::default()).unwrap();
        assert_eq!(waiting, ["pending", "source"]);
        cat.open_registered("source").unwrap();
        cat.expect("later").unwrap();
        let ds = cat.get("source").unwrap();
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let s = seen.clone();
        let attached = dir.path().join("attached");
        install(&ds, &cat, move |c| {
            s.lock().push(c.open_registered("pending"));
            s.lock().push(
                c.attach_expected("later", Attach::Directory(attached.clone()))
                    .map(drop),
            );
            // Both names keep their startup state for the startup code that owns them.
            assert!(c.is_opening("pending"));
            assert!(c.is_expected("later"));
        });
        drop(ds);
        let worker = cat.clone();
        assert!(bounded(move || worker.delete("source")).unwrap());
        for result in seen.lock().drain(..) {
            assert!(
                matches!(&result, Err(Error::Conflict(m)) if m.starts_with("catalog-disposing")),
                "{result:?}"
            );
        }
        assert!(cat.is_opening("pending") && cat.get("pending").is_none());
        assert!(cat.is_expected("later") && !dir.path().join("attached").exists());
        cat.open_registered("pending").unwrap();
        assert!(cat.get("pending").is_some() && !cat.is_opening("pending"));
        cat.attach_expected("later", Attach::Directory(dir.path().join("attached")))
            .unwrap();
        assert!(!cat.is_expected("later"));
    }

    #[cfg(feature = "backup")]
    #[test]
    fn a_reserved_replacement_from_a_close_callback_is_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        cat.create("target", &Default::default()).unwrap();
        let ds = cat.create("source", &Default::default()).unwrap();
        let staged = dir.path().join("databases").join(".restore-target-1");
        drop(Store::open(&staged, Default::default()).unwrap());
        let reservation = take_once(
            cat.reserve("target", ReservationKind::Restore, "1")
                .unwrap(),
        );
        let seen = Seen::default();
        let s = seen.clone();
        let path = staged.clone();
        install(&ds, &cat, move |c| {
            let r = reservation().expect("one close");
            let started = std::time::Instant::now();
            *s.lock() = Some(c.replace_restored_reserved(r, &path, "1", false).map(drop));
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "the refusal waited"
            );
        });
        drop(ds);
        let worker = cat.clone();
        assert!(bounded(move || worker.delete("source")).unwrap());
        assert_disposing(&seen);
        assert!(
            staged.join("CURRENT").exists(),
            "the staging directory stays"
        );
        assert!(cat.get("target").is_some());
    }

    #[cfg(feature = "backup")]
    #[test]
    fn a_reserved_replacement_releases_its_reservation_before_deferred_work() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        let ds = cat.create("target", &Default::default()).unwrap();
        let seen = Arc::new(parking_lot::Mutex::new(None));
        let s = seen.clone();
        install(&ds, &cat, move |c| {
            let s = s.clone();
            c.defer(move |c| {
                *s.lock() = Some(c.reserve("target", ReservationKind::Restore, "2").map(drop));
            });
        });
        drop(ds);
        let staged = dir.path().join("databases").join(".restore-target-1");
        drop(Store::open(&staged, Default::default()).unwrap());
        let r = cat
            .reserve("target", ReservationKind::Restore, "1")
            .unwrap();
        let worker = cat.clone();
        bounded(move || {
            worker
                .replace_restored_reserved(r, &staged, "1", false)
                .map(drop)
        })
        .unwrap();
        let reserved = seen.lock().take().expect("the deferred reservation ran");
        assert!(reserved.is_ok(), "{reserved:?}");
        assert!(cat.reserved_by("target").is_none());
    }
}

/// A views host that holds its worker inside a round once armed, as a slow round
/// does, until the test releases it.
struct HeldRoundHost {
    armed: std::sync::atomic::AtomicBool,
    entered: parking_lot::Mutex<std::sync::mpsc::Sender<()>>,
    release: parking_lot::Mutex<std::sync::mpsc::Receiver<()>>,
}
impl crate::incr::Host for HeldRoundHost {
    fn access(&self, _: Option<&str>) -> Result<Option<Arc<crate::access::GraphAccess>>> {
        Ok(None)
    }
    fn stored_query(&self, _: &str) -> Result<String> {
        unreachable!()
    }
    fn inference(&self) -> Option<crate::incr::Inference> {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let _ = self.entered.lock().send(());
            let _ = self
                .release
                .lock()
                .recv_timeout(std::time::Duration::from_secs(10));
        }
        None
    }
}

/// A views worker round that starts after a rename's or delete's preflight found no
/// other handle, as the first round of a new dataset does on a loaded host, holds the
/// dataset only for that round. It must not make the change fail, so the catalog keeps
/// the worker out of a round from the preflight until the close is over. `branch` puts
/// the worker on a cached branch instead of the dataset itself.
fn views_round_after_the_preflight(rename: bool, branch: bool) {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path(), Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let host = Arc::new(HeldRoundHost {
        armed: Default::default(),
        entered: parking_lot::Mutex::new(entered_tx),
        release: parking_lot::Mutex::new(release_rx),
    });
    let views = if branch {
        ds.create_branch("child", &Default::default()).unwrap();
        let child = ds.branch("child").unwrap();
        child.start_views(host.clone());
        child.inner_state().views.clone()
    } else {
        ds.start_views(host.clone());
        ds.inner_state().views.clone()
    };
    views.settle(Duration::from_secs(10));
    drop(ds);
    let armed = host.clone();
    let worker = views.clone();
    let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let copy = seen.clone();
    BEFORE_CLOSE.with_borrow_mut(|hook| {
        *hook = Some(Box::new(move || {
            armed.armed.store(true, std::sync::atomic::Ordering::SeqCst);
            worker.kick();
            // Without the pause the worker's round starts here and holds the state.
            let held = entered.recv_timeout(Duration::from_millis(500)).is_ok();
            copy.store(held, std::sync::atomic::Ordering::SeqCst);
        }))
    });
    let result = if rename {
        cat.rename("source", "renamed").map(drop)
    } else {
        cat.delete("source").map(|deleted| assert!(deleted))
    };
    BEFORE_CLOSE.with_borrow_mut(|hook| *hook = None);
    let _ = release.send(());
    result.unwrap();
    assert!(
        !seen.load(std::sync::atomic::Ordering::SeqCst),
        "a views round started between the preflight and the close"
    );
    if rename {
        assert!(cat.get("renamed").is_some());
    }
    assert!(cat.get("source").is_none());
}

#[test]
fn a_views_round_after_the_preflight_does_not_refuse_a_rename() {
    views_round_after_the_preflight(true, false);
}

#[test]
fn a_views_round_after_the_preflight_does_not_refuse_a_delete() {
    views_round_after_the_preflight(false, false);
}

#[test]
fn a_branch_views_round_after_the_preflight_does_not_refuse_a_rename() {
    views_round_after_the_preflight(true, true);
}

#[test]
fn a_branch_views_round_after_the_preflight_does_not_refuse_a_delete() {
    views_round_after_the_preflight(false, true);
}

/// A thread that deletes a cached branch drops it while it holds the branch cache, and
/// waits there for the branch's views round. A delete of the dataset from that round, as
/// a views host callback can start, must refuse once its wait for the cache ends instead
/// of waiting for the cache forever.
#[test]
fn a_delete_from_a_branch_round_does_not_wait_forever_for_the_branch_cache() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    struct CallbackHost {
        armed: AtomicBool,
        entered: parking_lot::Mutex<mpsc::Sender<()>>,
        go: parking_lot::Mutex<mpsc::Receiver<()>>,
        // taken by the callback, so that the host does not keep the catalog alive
        catalog: parking_lot::Mutex<Option<Catalog>>,
        result: parking_lot::Mutex<Option<Result<bool>>>,
    }
    impl crate::incr::Host for CallbackHost {
        fn access(&self, _: Option<&str>) -> Result<Option<Arc<crate::access::GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> Result<String> {
            unreachable!()
        }
        fn inference(&self) -> Option<crate::incr::Inference> {
            if self.armed.swap(false, Ordering::SeqCst) {
                let _ = self.entered.lock().send(());
                let _ = self.go.lock().recv_timeout(Duration::from_secs(10));
                let catalog = self.catalog.lock().take();
                *self.result.lock() = catalog.map(|c| c.delete("source"));
            }
            None
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let cat = Catalog::open(dir.path(), Default::default()).unwrap();
    let ds = cat.create("source", &Default::default()).unwrap();
    ds.create_branch("child", &Default::default()).unwrap();
    let child = ds.branch("child").unwrap();
    let (entered_tx, entered) = mpsc::channel();
    let (go, go_rx) = mpsc::channel();
    let host = Arc::new(CallbackHost {
        armed: AtomicBool::new(false),
        entered: parking_lot::Mutex::new(entered_tx),
        go: parking_lot::Mutex::new(go_rx),
        catalog: parking_lot::Mutex::new(Some(cat.clone())),
        result: parking_lot::Mutex::new(None),
    });
    child.start_views(host.clone());
    let views = child.inner_state().views.clone();
    views.settle(Duration::from_secs(10));
    drop(child);
    host.armed.store(true, Ordering::SeqCst);
    views.kick();
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    let parent = ds.clone();
    let (done_tx, done) = mpsc::channel();
    let deleter = std::thread::spawn(move || {
        let deleted = parent.delete_branch("child", true);
        let _ = done_tx.send(deleted.is_ok());
    });
    let start = Instant::now();
    while !ds.inner.branches.is_locked() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no branch deletion"
        );
        std::thread::yield_now();
    }
    go.send(()).unwrap();
    // The round ends once the delete gives up, and the branch deletion then finishes.
    let deleted = done
        .recv_timeout(Duration::from_secs(30))
        .expect("the delete waited for the branch cache without a bound");
    deleter.join().unwrap();
    assert!(deleted);
    let result = host.result.lock().take().expect("the callback ran");
    assert!(matches!(result, Err(Error::Conflict(_))), "{result:?}");
    drop(ds);
    assert!(cat.delete("source").unwrap());
}

#[test]
fn attach_existing_does_not_recreate_a_removed_database() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let saved = dir.path().join("saved");
    let cat = Catalog::memory(Default::default());
    drop(Store::open(&root, Default::default()).unwrap());
    // Model removal between the CLI's diagnostic check and the actual open.
    assert!(root.join("CURRENT").is_file());
    std::fs::rename(&root, &saved).unwrap();
    assert!(cat.attach_existing("local", &root).is_err());
    assert!(!root.exists());
    assert!(cat.get("local").is_none());

    std::fs::create_dir(&root).unwrap();
    assert!(cat.attach_existing("local", &root).is_err());
    assert!(!root.join("CURRENT").exists());
    assert!(cat.get("local").is_none());

    let ds = cat.attach_existing("local", &saved).unwrap();
    assert_eq!(ds.store().root(), Some(saved.as_path()));
    assert!(cat.get("local").is_some());
}

#[test]
fn interrupted_archive_staging_is_removed_on_open() {
    let dir = tempfile::tempdir().unwrap();
    drop(Catalog::open(dir.path(), Default::default()).unwrap());
    let stage = dir.path().join("databases/.archive-interrupted");
    std::fs::create_dir_all(stage.join("gen-0001")).unwrap();
    let _catalog = Catalog::open(dir.path(), Default::default()).unwrap();
    assert!(!stage.exists());
}

#[test]
fn release_notification_follows_the_last_clone_and_unlock() {
    use std::sync::mpsc::TryRecvError;
    let dir = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(dir.path(), Default::default()).unwrap();
    let worker = catalog.clone();
    let released = catalog.release_notification();
    drop(catalog);
    assert_eq!(released.try_recv(), Err(TryRecvError::Empty));
    assert!(matches!(
        lock_data_dir(dir.path()),
        Err(Error::Locked { .. })
    ));
    drop(worker);
    assert_eq!(released.try_recv(), Err(TryRecvError::Disconnected));
    let _lock = lock_data_dir(dir.path()).unwrap();
}
