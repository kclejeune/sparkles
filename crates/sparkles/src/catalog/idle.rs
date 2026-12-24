//! Lazy registrations use the same registry row, WAL recovery and exclusive
//! close as eager startup and deletion. No durable state transition is needed.
use super::*;

impl Catalog {
    /// Leave a verified local registration closed until authorized demand.
    /// Missing roots, legacy registrations and timer owners take the normal
    /// startup path, including its refusal reporting.
    #[doc(hidden)]
    pub fn defer_registered(&self, name: &str) -> Result<bool> {
        let Some(epoch) = self.inner.opening.lock().get(name).cloned() else {
            return Ok(false);
        };
        // Older registries can carry the only copy of an automatic reasoning
        // schedule. Do not deserialize that record on the discovery path.
        let expected = self.inner.detached.lock().get(name).and_then(|d| {
            matches!(d.reasoning, DetachedReasoning::Current(None))
                .then_some(d.id)
                .flatten()
        });
        if self.inner.startup_delete_refusals.contains_key(name)
            || !Store::can_defer(&self.database_dir(name)?, expected)?
        {
            return Ok(false);
        }
        let _g = self.manage()?;
        let mut opening = self.inner.opening.lock();
        if !opening
            .get(name)
            .is_some_and(|live| Arc::ptr_eq(live, &epoch))
        {
            return Ok(false);
        }
        let mut detached = self.inner.detached.lock();
        let Some(d) = detached.get_mut(name) else {
            return Ok(false);
        };
        d.lazy = Some(Uuid::new_v4());
        opening.remove(name);
        Ok(true)
    }

    /// Identity of a single closed interval, including a failed attempt.
    #[doc(hidden)]
    pub fn idle_epoch(&self, name: &str) -> Option<Uuid> {
        self.inner.detached.lock().get(name)?.lazy
    }

    /// Claim the registration before touching the filesystem. Management
    /// refuses a delete or replacement while recovery owns this name.
    #[doc(hidden)]
    pub fn wake_registered(
        &self,
        name: &str,
        expected: Uuid,
        prepare: impl FnOnce(&Dataset) -> Result<()>,
    ) -> Result<()> {
        let progress = Arc::default();
        {
            let _g = self.manage()?;
            if self.idle_epoch(name) != Some(expected)
                || self.reserved_by(name).is_some()
                || self.is_opening(name)
            {
                return Err(Error::Conflict(format!(
                    "dataset /{name} changed before open"
                )));
            }
            self.inner
                .opening
                .lock()
                .insert(name.into(), Arc::clone(&progress));
            self.inner.refused.lock().remove(name);
        }
        self.finish_open(name, progress, prepare)
    }

    /// Refuse on any remaining owner. A failed reservation puts the exact
    /// allocation back before releasing admission. A successful one keeps
    /// the registry record even while the store drains and drops its locks.
    #[doc(hidden)]
    pub fn unload_idle(
        &self,
        name: &str,
        open_id: u64,
        on_closed: impl FnOnce(u64, &Store),
    ) -> Result<bool> {
        let _g = self.manage()?;
        self.require_determinate_registry(name)?;
        if self.reserved_by(name).is_some() {
            return Ok(false);
        }
        let mut runtimes = Vec::new();
        let _paused = self.pause_managed_views(name, &mut runtimes)?;
        let mut map = Some(self.inner.entries.write());
        let entries = map.as_mut().expect("entries");
        let Some(entry) = entries.get(name) else {
            return Ok(false);
        };
        if entry.attached
            || entry.kind != DatasetKind::Persistent
            || entry.dataset.state().open_id != open_id
            || entry.dataset.in_use()
            || entry.dataset.idle_pinned_paused()
        {
            return Ok(false);
        }
        let entry = entries.remove(name).expect("checked");
        let worker = entry.dataset.state().views_worker.get().cloned();
        self.hold_closing_locked(name, &entry.dataset, entry.revision);
        let closed = {
            let _disposing = self.disposal_scope();
            entry
                .dataset
                .close_for_disposal(|| drop(map.take()), on_closed)
        };
        match closed {
            Ok(reasoning) => {
                drop(_paused);
                if let Some(worker) = worker {
                    worker.join();
                }
                let mut detached = self.inner.detached.lock();
                let d = detached.get_mut(name).expect("registration retained");
                d.reasoning = reasoning.into();
                d.lazy = Some(Uuid::new_v4());
                Ok(true)
            }
            Err(refused) => {
                self.inner.detached.lock().remove(name);
                map.as_mut().expect("exclusive").insert(
                    name.into(),
                    Entry {
                        dataset: refused.dataset,
                        ..entry
                    },
                );
                drop(map);
                if let Some(panic) = refused.panic {
                    std::panic::resume_unwind(panic);
                }
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deferred() -> (tempfile::TempDir, Catalog, Uuid) {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(catalog.create("ds", &Default::default()).unwrap());
        drop(catalog);
        let (catalog, _) = Catalog::open_deferred(dir.path(), Default::default()).unwrap();
        assert!(catalog.defer_registered("ds").unwrap());
        let epoch = catalog.idle_epoch("ds").unwrap();
        (dir, catalog, epoch)
    }

    #[test]
    fn opening_fences_delete_and_recreation_fences_stale_wakeups() {
        let (_dir, catalog, epoch) = deferred();
        let (tx, rx) = std::sync::mpsc::channel();
        let (go, resume) = std::sync::mpsc::channel();
        let c = catalog.clone();
        let opener = std::thread::spawn(move || {
            c.wake_registered("ds", epoch, |ds| {
                tx.send(ds.dataset_id()).unwrap();
                resume.recv().unwrap();
                Ok(())
            })
        });
        let id = rx.recv().unwrap();
        assert!(catalog.delete("ds").is_err());
        assert!(catalog.wake_registered("ds", epoch, |_| panic!()).is_err());
        go.send(()).unwrap();
        opener.join().unwrap().unwrap();
        assert!(catalog.delete("ds").unwrap());
        let new = catalog.create("ds", &Default::default()).unwrap();
        assert_ne!(new.dataset_id(), id);
        assert!(catalog.wake_registered("ds", epoch, |_| panic!()).is_err());
        assert_eq!(catalog.get("ds").unwrap().dataset_id(), new.dataset_id());
    }

    #[test]
    fn failed_prepare_retries_and_history_capture_prevents_close() {
        let (_dir, catalog, epoch) = deferred();
        assert!(
            catalog
                .wake_registered("ds", epoch, |_| Err(Error::Cancelled))
                .is_err()
        );
        assert!(catalog.refusal("ds").is_some());
        assert!(!catalog.is_opening("ds"));
        catalog.wake_registered("ds", epoch, |_| Ok(())).unwrap();
        let ds = catalog.get("ds").unwrap();
        let open = ds.state().open_id;
        let cursor = ds.select_cursor("SELECT * WHERE { ?s ?p ?o }").unwrap();
        ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
            .unwrap();
        let capture = ds.store().backup_capture("history").unwrap();
        drop(ds);
        assert!(!catalog.unload_idle("ds", open, |_, _| panic!()).unwrap());
        drop(capture);
        assert!(!catalog.unload_idle("ds", open, |_, _| panic!()).unwrap());
        drop(cursor);
        assert!(catalog.unload_idle("ds", open, |_, _| {}).unwrap());
        assert_ne!(catalog.idle_epoch("ds"), Some(epoch));
        assert!(catalog.wake_registered("ds", epoch, |_| panic!()).is_err());
        assert!(catalog.delete("ds").unwrap());
    }

    #[test]
    fn grouped_update_releases_idle_main_and_branch_after_last_reader() {
        for branch in [false, true] {
            for iterate in [false, true] {
                let (_dir, catalog, epoch) = deferred();
                catalog.wake_registered("ds", epoch, |_| Ok(())).unwrap();
                let ds = catalog.get("ds").unwrap();
                let open = ds.state().open_id;
                let target = if branch {
                    ds.create_branch("dev", &Default::default()).unwrap();
                    ds.branch("dev").unwrap()
                } else {
                    ds.clone()
                };
                assert!(target.store().groups_commits());
                let id = target.store().branch_id();
                let member = target.state().open_id;
                target
                    .update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
                    .unwrap();
                let iter = iterate.then(|| target.quads(None, None, None, None));
                drop((target, ds));
                let unload = || {
                    if branch {
                        catalog.get("ds").unwrap().unload_branch("dev", id, member)
                    } else {
                        catalog.unload_idle("ds", open, |_, _| {}).unwrap()
                    }
                };
                if let Some(iter) = iter {
                    assert!(!unload());
                    drop(iter);
                }
                assert!(unload(), "branch={branch}, iterate={iterate}");
            }
        }
    }

    #[cfg(any(unix, windows))]
    fn format6_readers(partial: bool) -> (tempfile::TempDir, Catalog, crate::dataset::QuadIter) {
        let (dir, catalog, epoch) = deferred();
        catalog.wake_registered("ds", epoch, |_| Ok(())).unwrap();
        let ds = catalog.get("ds").unwrap();
        let open = ds.state().open_id;
        ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> . <urn:t> <urn:p> <urn:o> }")
            .unwrap();
        ds.store()
            .compact_with(&crate::store::CompactOptions {
                format6: true,
                ..Default::default()
            })
            .unwrap();
        let mut iter = ds.quads(None, None, None, None);
        if partial {
            iter.next().unwrap().unwrap();
        }
        ds.update("INSERT DATA { <urn:u> <urn:p> <urn:o> }")
            .unwrap();
        drop(ds);
        assert!(!catalog.unload_idle("ds", open, |_, _| panic!()).unwrap());
        (dir, catalog, iter)
    }

    // Unix permits a directory rename with open mappings. NTFS refuses it.
    #[cfg(unix)]
    #[test]
    fn format6_quad_iterators_and_detached_snapshots_survive_catalog_moves() {
        for partial in [false, true] {
            let (_dir, catalog, iter) = format6_readers(partial);
            let retained = iter.snapshot().clone();
            let moved = catalog.rename("ds", "moved").unwrap();
            assert_eq!(
                iter.collect::<Result<Vec<_>>>().unwrap().len(),
                if partial { 1 } else { 2 }
            );
            drop(moved);
            catalog.delete("moved").unwrap();
            assert_eq!(
                retained
                    .perm(crate::index::Perm::Pos)
                    .decode_block(0)
                    .unwrap()
                    .len(),
                2
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn format6_readers_survive_rename_rollback_until_mappings_close() {
        for partial in [false, true] {
            let (_dir, catalog, iter) = format6_readers(partial);
            let retained = iter.snapshot().clone();
            let original = catalog.get("ds").unwrap();
            let id = original.dataset_id();
            let open = original.state().open_id;
            drop(original);
            assert!(matches!(catalog.rename("ds", "moved"), Err(Error::Io(_))));
            assert!(catalog.get("moved").is_none());
            let ds = catalog.get("ds").unwrap();
            assert_eq!(ds.dataset_id(), id);
            assert_ne!(ds.state().open_id, open);
            assert_eq!(
                ds.quads(None, None, None, None)
                    .collect::<Result<Vec<_>>>()
                    .unwrap()
                    .len(),
                3
            );
            drop(ds);
            assert_eq!(
                iter.collect::<Result<Vec<_>>>().unwrap().len(),
                if partial { 1 } else { 2 }
            );
            assert_eq!(
                retained
                    .perm(crate::index::Perm::Pos)
                    .decode_block(0)
                    .unwrap()
                    .len(),
                2
            );
            drop(retained);
            catalog.rename("ds", "moved").unwrap();
            assert!(catalog.get("ds").is_none());
            assert!(catalog.get("moved").is_some());
        }
    }

    #[test]
    fn ask_history_requires_residency() {
        let (dir, catalog, epoch) = deferred();
        catalog.wake_registered("ds", epoch, |_| Ok(())).unwrap();
        let ds = catalog.get("ds").unwrap();
        let open = ds.state().open_id;
        let root = dir.path().join("databases/ds");
        std::fs::write(root.join("asks.json"), b"{}").unwrap();
        assert!(!Store::can_defer(&root, Some(ds.dataset_id())).unwrap());
        drop(ds);
        assert!(!catalog.unload_idle("ds", open, |_, _| panic!()).unwrap());
    }

    #[test]
    fn resident_branch_pins_parent_until_both_are_idle() {
        let (_dir, catalog, epoch) = deferred();
        catalog.wake_registered("ds", epoch, |_| Ok(())).unwrap();
        let ds = catalog.get("ds").unwrap();
        let open = ds.state().open_id;
        ds.create_branch("dev", &Default::default()).unwrap();
        let branch = ds.branch("dev").unwrap();
        let id = branch.store().branch_id();
        let member = branch.state().open_id;
        assert!(!ds.unload_branch("dev", id, member));
        drop(branch);
        drop(ds);
        assert!(!catalog.unload_idle("ds", open, |_, _| panic!()).unwrap());
        let ds = catalog.get("ds").unwrap();
        assert!(ds.unload_branch("dev", id, member));
        assert!(ds.store().branch_set().unwrap().open_stores().is_empty());
        drop(ds);
        assert!(catalog.unload_idle("ds", open, |_, _| {}).unwrap());
        catalog
            .wake_registered("ds", catalog.idle_epoch("ds").unwrap(), |_| Ok(()))
            .unwrap();
        let ds = catalog.get("ds").unwrap();
        assert!(ds.cached_branch("dev").unwrap().is_none());
        assert_ne!(ds.branch("dev").unwrap().state().open_id, member);
    }

    #[test]
    fn cold_discovery_is_local_and_backend_failure_is_retryable() {
        use crate::store::tier::{SegmentBackend, SegmentTier};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        struct Backend {
            objects: Mutex<BTreeMap<String, Vec<u8>>>,
            offline: AtomicBool,
            gets: AtomicUsize,
        }
        impl SegmentBackend for Backend {
            fn id(&self) -> Uuid {
                Uuid::from_u128(42)
            }
            fn create(&self, key: &str, _: u64, body: &mut dyn Read) -> Result<String> {
                let mut data = Vec::new();
                body.read_to_end(&mut data)?;
                self.objects.lock().entry(key.to_string()).or_insert(data);
                Ok("v1".into())
            }
            fn get(&self, key: &str, _: &str) -> Result<Box<dyn Read + Send>> {
                self.gets.fetch_add(1, SeqCst);
                if self.offline.load(SeqCst) {
                    return Err(Error::Cancelled);
                }
                Ok(Box::new(std::io::Cursor::new(
                    self.objects.lock()[key].clone(),
                )))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(Backend {
            objects: Default::default(),
            offline: false.into(),
            gets: 0.into(),
        });
        let cache = dir.path().join("cache");
        let tier = SegmentTier::open(&cache, backend.clone(), 1 << 20).unwrap();
        let opts = StoreOptions {
            segment_tier: Some(tier.clone()),
            ..Default::default()
        };
        let cat = Catalog::open(dir.path(), opts.clone().into()).unwrap();
        let ds = cat.create("ds", &Default::default()).unwrap();
        ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
            .unwrap();
        ds.store()
            .compact_with(&crate::store::CompactOptions {
                format6: true,
                ..Default::default()
            })
            .unwrap();
        assert!(backend.gets.load(SeqCst) > 0);
        drop((ds, cat));
        tier.evict().unwrap();
        backend.gets.store(0, SeqCst);
        backend.offline.store(true, SeqCst);
        let (cat, _) = Catalog::open_deferred(dir.path(), opts.into()).unwrap();
        assert!(cat.defer_registered("ds").unwrap());
        let epoch = cat.idle_epoch("ds").unwrap();
        let read = |ds: &Dataset| {
            ds.store()
                .snapshot()
                .perm(crate::index::Perm::Pos)
                .decode_block(0)
                .map(drop)
        };
        assert_eq!(backend.gets.load(SeqCst), 0);
        assert!(
            cat.wake_registered("ds", epoch, |ds| {
                assert_eq!(backend.gets.load(SeqCst), 0);
                read(ds)
            })
            .is_err()
        );
        assert!(backend.gets.load(SeqCst) > 0);
        assert!(cat.get("ds").is_none());
        backend.offline.store(false, SeqCst);
        cat.wake_registered("ds", epoch, read).unwrap();
        let snap = cat.get("ds").unwrap().store().snapshot();
        drop((cat, tier));
        assert!(SegmentTier::open(&cache, backend.clone(), 1 << 20).is_err());
        snap.perm(crate::index::Perm::Pso).decode_block(0).unwrap();
        drop(snap);
        assert!(SegmentTier::open(&cache, backend, 1 << 20).is_ok());
    }

    #[test]
    fn unload_branch_waits_for_inflight_views_round() {
        struct BlockingHost {
            entered: std::sync::mpsc::Sender<()>,
            release: parking_lot::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        }
        impl crate::incr::Host for BlockingHost {
            fn access(&self, _: Option<&str>) -> Result<Option<Arc<crate::access::GraphAccess>>> {
                Ok(None)
            }
            fn stored_query(&self, _: &str) -> Result<String> {
                unreachable!()
            }
            fn inference(&self) -> Option<crate::incr::Inference> {
                let _ = self.entered.send(());
                if let Some(rx) = self.release.lock().take() {
                    let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
                }
                None
            }
        }
        let (_dir, catalog, epoch) = deferred();
        catalog.wake_registered("ds", epoch, |_| Ok(())).unwrap();
        let ds = catalog.get("ds").unwrap();
        let open = ds.state().open_id;
        ds.create_branch("dev", &Default::default()).unwrap();
        let branch = ds.branch("dev").unwrap();
        let id = branch.store().branch_id();
        let member = branch.state().open_id;
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        branch.start_views(Arc::new(BlockingHost {
            entered: entered_tx,
            release: parking_lot::Mutex::new(Some(release_rx)),
        }));
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        drop(branch);
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let _ = release_tx.send(());
        });
        assert!(ds.unload_branch("dev", id, member));
        releaser.join().unwrap();
        assert!(ds.store().branch_set().unwrap().open_stores().is_empty());
        drop(ds);
        assert!(catalog.unload_idle("ds", open, |_, _| {}).unwrap());
    }
}
