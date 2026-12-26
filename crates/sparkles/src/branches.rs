//! Branches of a persistent or in-memory dataset
//! ([F09](../../../docs/specs/F09-branches-and-merges.md)).
//!
//! The branch operations are methods of the dataset's own store
//! ([`Store::create_branch`](crate::store::Store::create_branch),
//! [`Store::merge`](crate::store::Store::merge), [`Store::branches`](crate::store::Store::branches),
//! …), reached through [`Dataset::store`]. [`Dataset::branch`] gives a `Dataset` bound
//! to one branch, for reads and writes with the usual API.

use crate::Dataset;
use crate::Result;
use crate::branch::{BranchInfo, BranchOptions, MergeOptions, MergeOutcome, MergeReport};
use crate::store::{CommitGraph, CommitGraphOptions};

impl Dataset {
    /// The dataset bound to branch `name`: reads and writes go to that branch. `main`
    /// is this dataset itself. Branch operations (create, merge, delete) are made on
    /// the dataset that owns the branches, the one [`Dataset::open`] returned.
    pub fn branch(&self, name: &str) -> Result<Dataset> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        if name == crate::branch::MAIN {
            return Ok(self.clone());
        }
        let id = self.store().branch_id_of(name)?;
        let ds = match self.cached_branch_by_id(name, id) {
            Some(ds) => ds,
            None => self.unprepared_branch(name, id)?,
        };
        ds.await_prepared_views();
        Ok(ds)
    }

    /// Like [`branch`](Self::branch), refusing with `branch-changed` unless `name` still
    /// resolves to `expected_id`.
    pub fn branch_with_id(&self, name: &str, expected_id: uuid::Uuid) -> Result<Dataset> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        let ds = self.unprepared_branch(name, expected_id)?;
        if name != crate::branch::MAIN {
            ds.await_prepared_views();
        }
        Ok(ds)
    }

    /// Bring the views maintained at commit of this branch to the head, once after it was
    /// opened, or wait for the lookup that does. The branch cache can hold a branch before
    /// that, so every lookup passes through here before it hands the branch out. A server
    /// that defers the views prepares them with its own host. The caller holds no lock
    /// that an evaluation needs, such as those of a branch creation.
    fn await_prepared_views(&self) {
        if !self.state().defer_views {
            self.state().views_prepared.get_or_init(|| {
                #[cfg(test)]
                if let Some(owner) = self.owner_state() {
                    let hook = owner.before_branch_views.lock().take();
                    if let Some(hook) = hook {
                        hook();
                    }
                }
                self.prepare_views()
            });
        }
    }

    /// Branch `name`, opened when it is not in the cache, whose views may not be prepared.
    fn unprepared_branch(&self, name: &str, expected_id: uuid::Uuid) -> Result<Dataset> {
        if name == crate::branch::MAIN {
            if self.store().dataset_id() != expected_id {
                return Err(crate::Error::Conflict(format!(
                    "branch {name} changed before execution; retry"
                )));
            }
            return Ok(self.clone());
        }
        let id = self.store().branch_id_of(name)?;
        if id != expected_id {
            return Err(crate::Error::Conflict(format!(
                "branch {name} changed before execution; retry"
            )));
        }
        if let Some(ds) = self.cached_branch_by_id(name, expected_id) {
            return Ok(ds);
        }
        let upstream = if self.store().root().is_none() {
            self.store()
                .branch_upstream_name(name)?
                .filter(|n| n != crate::branch::MAIN)
                .map(|n| self.unprepared_branch(&n, self.store().branch_id_of(&n)?))
                .transpose()?
        } else {
            None
        };
        if let Some(set) = self.store().branch_set() {
            set.check_member_wait(expected_id)?;
        }
        let gate = self.branch_gate(expected_id);
        let _opening = gate.lock();
        if let Some(ds) = self.cached_branch_by_id(name, expected_id) {
            return Ok(ds);
        }
        // No branch-cache lock during recovery. Never create an empty
        // replacement for a missing persistent branch.
        let store = if self.store().root().is_some() {
            self.store().branch_existing_with_id(name, expected_id)?
        } else {
            self.store()
                .listed_branch_by_id_until(expected_id, &Default::default())?
                .ok_or_else(|| {
                    crate::Error::Conflict(format!("branch {name} changed before execution; retry"))
                })?
        }
        .shared()
        .expect("non-main branch");
        if store.branch_id() != expected_id {
            return Err(crate::Error::Conflict(format!(
                "branch {name} changed before execution; retry"
            )));
        }
        if self.store().branch_id_of(name)? != expected_id {
            return Err(crate::Error::Conflict(format!(
                "branch {name} changed before execution; retry"
            )));
        }
        let ds = self.open_branch_store(store, upstream.as_ref().unwrap_or(self))?;
        let mut branches = self.state().branches.lock();
        if self.store().branch_id_of(name)? != expected_id {
            return Err(crate::Error::Conflict(format!(
                "branch {name} changed during open"
            )));
        }
        self.cache_branch(&mut branches, name, &ds);
        Ok(ds)
    }

    fn branch_gate(&self, id: uuid::Uuid) -> std::sync::Arc<parking_lot::Mutex<()>> {
        let mut gates = self.state().branch_gates.lock();
        gates.retain(|_, gate| gate.strong_count() != 0);
        if let Some(gate) = gates.get(&id).and_then(std::sync::Weak::upgrade) {
            return gate;
        }
        let gate = std::sync::Arc::new(parking_lot::Mutex::new(()));
        gates.insert(id, std::sync::Arc::downgrade(&gate));
        gate
    }

    /// Close a single persistent branch only after its last facade lease.
    #[doc(hidden)]
    pub fn unload_branch(&self, name: &str, id: uuid::Uuid, open_id: u64) -> bool {
        if self.store().root().is_none() || name == crate::branch::MAIN {
            return false;
        }
        let gate = self.branch_gate(id);
        let Some(_opening) = gate.try_lock() else {
            return false;
        };
        self.store().branch_set().is_some_and(|set| {
            set.unload_member_with(id, || self.close_branch_facade(name, id, open_id))
        })
    }

    fn close_branch_facade(&self, name: &str, id: uuid::Uuid, open_id: u64) -> bool {
        let views = {
            let Some(branches) = self.state().branches.try_lock() else {
                return false;
            };
            let Some(ds) = branches.get(name) else {
                return false;
            };
            if ds.state().open_id != open_id
                || ds.store().branch_id() != id
                || self.store().branch_id_of(name).ok() != Some(id)
            {
                return false;
            }
            ds.state().views.clone()
        };
        // Wait for an in-flight views round (such as the initial round after
        // opening the branch) before checking ownership, matching catalog
        // unload_idle. Release the branch cache while waiting so unrelated
        // branch lookups are not blocked.
        let until = std::time::Instant::now() + crate::catalog::WORKER_WAIT;
        let Some(_pause) = views.pause_worker(until) else {
            return false;
        };
        let Some(mut branches) = self.state().branches.try_lock_until(until) else {
            return false;
        };
        let Some(ds) = branches.get_mut(name) else {
            return false;
        };
        if !std::sync::Arc::ptr_eq(&ds.state().views, &views)
            || ds.state().open_id != open_id
            || ds.store().branch_id() != id
            || ds.idle_pinned_paused()
            || self.store().branch_id_of(name).ok() != Some(id)
        {
            return false;
        }
        let Ok(frozen) = ds.inner.reference.link.freeze() else {
            return false;
        };
        if std::sync::Arc::get_mut(&mut ds.inner).is_none() {
            frozen.restore(&ds.inner);
            return false;
        }
        let worker = ds.state().views_worker.get().cloned();
        frozen.close();
        let ds = branches.remove(name);
        drop(branches);
        drop(ds);
        drop(_pause);
        if let Some(worker) = worker {
            worker.join();
        }
        true
    }

    fn cache_branch(
        &self,
        branches: &mut std::collections::BTreeMap<String, Dataset>,
        name: &str,
        ds: &Dataset,
    ) {
        self.state()
            .branch_handles
            .lock()
            .push(ds.state_reference());
        branches.insert(name.to_string(), ds.clone());
    }

    fn open_branch_store(
        &self,
        store: std::sync::Arc<crate::store::Store>,
        source: &Dataset,
    ) -> Result<Dataset> {
        let ds = Dataset::from_shared_with_owner(
            store,
            self.state_reference(),
            crate::DatasetOptions {
                store: self.store().options().clone(),
                name: self.name().map(str::to_string),
                closure_cache_triples: self.state().closure_cache_triples,
                defer_views: self.state().defer_views,
                views: self.state().views.options(),
                pool: self.state().pool.clone(),
                ..Default::default()
            },
        )?;
        if ds.store().root().is_none() {
            ds.state().inherit_reasoning(source.state())?;
            {
                let mut dst = ds.state().rdfs.write();
                *dst = source.state().rdfs.read().as_ref().map(|r| {
                    std::sync::Arc::new(crate::sparql::rdfs::RdfsOnRead::new(r.source.clone()))
                });
                ds.state().bump_query_config_revision();
            }
            let guard = source
                .write_guard()
                .map(|guard| guard.fork_for_store(ds.store()))
                .transpose()?;
            ds.set_write_guard(guard);
        }
        let fork_root = ds.store().root().and_then(|_| {
            let fork = ds.store().branch_from()?;
            let upstream = self.store().upstream_store(fork.branch_id).ok()?;
            upstream.root().map(std::path::Path::to_path_buf)
        });
        self.state().views.follow_branch(
            &ds.state().views,
            &ds.store().branch_name(),
            ds.store().root().map(std::path::Path::to_path_buf),
            fork_root,
        )?;
        Ok(ds)
    }

    /// An already cached handle for this currently listed branch. This host
    /// ownership lookup never opens a Store or captures a writer-owned head.
    #[doc(hidden)]
    pub fn cached_branch(&self, name: &str) -> Result<Option<Dataset>> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        if name == crate::branch::MAIN {
            return Ok(Some(self.clone()));
        }
        let id = self.store().branch_id_of(name)?;
        let cached = self.cached_branch_by_id(name, id);
        if let Some(ds) = &cached {
            ds.await_prepared_views();
        }
        Ok(cached)
    }

    fn cached_branch_by_id(&self, name: &str, id: uuid::Uuid) -> Option<Dataset> {
        let branches = self.state().branches.lock();
        branches
            .get(name)
            .filter(|ds| ds.store().branch_id() == id)
            // Rename publishes the table before it can rekey this cache. A
            // live transaction still owns the same identity under the old key.
            .or_else(|| branches.values().find(|ds| ds.store().branch_id() == id))
            .cloned()
    }

    /// The branches, `main` first.
    pub fn branches(&self) -> Result<Vec<BranchInfo>> {
        self.store().branches()
    }

    /// Branch `name`, `main` included.
    pub fn branch_info(&self, name: &str) -> Result<BranchInfo> {
        self.store().branch_info(name)
    }

    /// Protect branch `name` from writes other than merges, or lift the protection.
    pub fn set_branch_protected(&self, name: &str, on: bool) -> Result<BranchInfo> {
        self.store().set_branch_protected(name, on)
    }

    /// Set or clear the note of branch `name`.
    pub fn set_branch_note(&self, name: &str, note: Option<String>) -> Result<BranchInfo> {
        self.store().set_branch_note(name, note)
    }

    /// Create branch `name` (see [`Store::create_branch`](crate::store::Store::create_branch)).
    pub fn create_branch(&self, name: &str, o: &BranchOptions) -> Result<BranchInfo> {
        self.create_branch_checked(name, o, false)
    }

    /// Create the `git/<remote>/<ref>` tracking branch `name`, a name ordinary creation
    /// refuses. Only the Git importer creates these (F25 Phase 3).
    pub(crate) fn create_git_tracking_branch(
        &self,
        name: &str,
        o: &BranchOptions,
    ) -> Result<BranchInfo> {
        self.create_branch_checked(name, o, true)
    }

    fn create_branch_checked(
        &self,
        name: &str,
        o: &BranchOptions,
        tracking: bool,
    ) -> Result<BranchInfo> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        let prepare = |upstream: &crate::store::Store,
                       store: std::sync::Arc<crate::store::Store>| {
            // An evaluation of the source's views must not run or be waited for here.
            let source = self.unprepared_branch(
                &upstream.branch_name(),
                self.store().branch_id_of(&upstream.branch_name())?,
            )?;
            if source.store().branch_id() != upstream.branch_id() {
                return Err(crate::Error::invalid(
                    "the upstream branch changed during creation",
                ));
            }
            let ds = self.open_branch_store(store, &source)?;
            // Keep racing opens behind the cache lock from core publication
            // until they can see the fully initialized handle.
            let mut branches = self.state().branches.lock();
            Ok(move || self.cache_branch(&mut branches, name, &ds))
        };
        let info = if tracking {
            self.store()
                .create_git_tracking_branch_with_memory_init(name, o, prepare)
        } else {
            self.store()
                .create_branch_with_memory_init(name, o, prepare)
        }?;
        // An in-memory branch opens with its creation, which holds locks that an
        // evaluation must not wait under.
        if let Some(ds) = self.cached_branch_by_id(name, info.id) {
            ds.await_prepared_views();
        }
        Ok(info)
    }

    /// Relink a persistent linked branch to main's current immutable index without
    /// changing its head, identity or state. Ordinary compaction still builds an
    /// independent index. Historical pins and concurrent writes remain readable.
    pub fn relink_branch(
        &self,
        name: &str,
        options: &crate::store::CompactOptions,
    ) -> Result<crate::store::CompactReport> {
        self.store().relink_branch(name, options)
    }

    /// [`relink_branch`](Self::relink_branch) with shared cancellation and progress.
    pub fn relink_branch_with(
        &self,
        name: &str,
        options: &crate::store::CompactOptions,
        ctl: &crate::task::Control,
    ) -> Result<crate::store::CompactReport> {
        ctl.check()?;
        let mut options = options.clone();
        options.cancel = Some(ctl.cancel.flag());
        let progress = ctl.progress.clone();
        if progress.is_some() {
            progress.report(0.0, "relinking branch");
            let p = progress.clone();
            // the fraction of each stage a relink reports, kept for other messages
            let reached = std::sync::Mutex::new(0.0f32);
            options.progress = Some(std::sync::Arc::new(move |message: &str| {
                let mut reached = reached.lock().unwrap_or_else(|e| e.into_inner());
                *reached = relink_fraction(message).unwrap_or(*reached).max(*reached);
                p.report(*reached, message)
            }));
        }
        let report = self.store().relink_branch(name, &options)?;
        progress.report(1.0, "relinked branch");
        Ok(report)
    }

    /// Merge branch `source` into `target` (see [`Store::merge`](crate::store::Store::merge)).
    pub fn merge(&self, source: &str, target: &str, o: &MergeOptions) -> Result<MergeOutcome> {
        self.store().merge(source, target, o)
    }

    /// [`merge`](Self::merge) under `ctl`: cancelled at its next check, with nothing
    /// published, and reporting its stages (a replay, each commit) to its progress.
    pub fn merge_with(
        &self,
        source: &str,
        target: &str,
        o: &MergeOptions,
        ctl: &crate::task::Control,
    ) -> Result<MergeOutcome> {
        ctl.check()?;
        self.store()
            .merge(source, target, &o.clone().with_control(ctl))
    }

    /// What merging `source` into `target` would do, without writing (see
    /// [`Store::preview_merge`](crate::store::Store::preview_merge)).
    pub fn preview_merge(
        &self,
        source: &str,
        target: &str,
        o: &MergeOptions,
    ) -> Result<MergeReport> {
        self.store().preview_merge(source, target, o)
    }

    /// Revert commit `commit` of branch `branch`'s history on that branch (see
    /// [`Store::revert`](crate::store::Store::revert)).
    pub fn revert(&self, branch: &str, commit: u64, o: &MergeOptions) -> Result<MergeOutcome> {
        self.store().revert(branch, commit, o)
    }

    /// What reverting commit `commit` on branch `branch` would do, without writing.
    pub fn preview_revert(
        &self,
        branch: &str,
        commit: u64,
        o: &MergeOptions,
    ) -> Result<MergeReport> {
        self.store().preview_revert(branch, commit, o)
    }

    /// Apply commit `commit` of branch `source`'s history to branch `target` (see
    /// [`Store::cherry_pick`](crate::store::Store::cherry_pick)).
    pub fn cherry_pick(
        &self,
        source: &str,
        commit: u64,
        target: &str,
        o: &MergeOptions,
    ) -> Result<MergeOutcome> {
        self.store().cherry_pick(source, commit, target, o)
    }

    /// What applying commit `commit` of `source` to `target` would do, without writing.
    pub fn preview_cherry_pick(
        &self,
        source: &str,
        commit: u64,
        target: &str,
        o: &MergeOptions,
    ) -> Result<MergeReport> {
        self.store().preview_cherry_pick(source, commit, target, o)
    }

    /// Rename branch `name` to `new` (see
    /// [`Store::rename_branch`](crate::store::Store::rename_branch)).
    pub fn rename_branch(&self, name: &str, new: &str) -> Result<BranchInfo> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        let info = self.store().rename_branch(name, new)?;
        let mut branches = self.state().branches.lock();
        if let Some(ds) = branches.remove(name) {
            self.state()
                .views
                .rename_view_branch(&ds.state().views, new);
            branches.insert(new.to_string(), ds);
        }
        Ok(info)
    }

    /// Rename branch `name` to `new` only while `name` resolves to `expected_id`.
    pub fn rename_branch_id(
        &self,
        name: &str,
        expected_id: uuid::Uuid,
        new: &str,
    ) -> Result<crate::branch::BranchInfo> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        let info = self.store().rename_branch_id(name, expected_id, new)?;
        let mut branches = self.state().branches.lock();
        if let Some(ds) = branches.remove(name) {
            self.state()
                .views
                .rename_view_branch(&ds.state().views, new);
            branches.insert(new.to_string(), ds);
        }
        Ok(info)
    }

    /// Delete branch `name` with options, which can re-parent the branches created from
    /// it (see [`Store::delete_branch_with`](crate::store::Store::delete_branch_with)).
    pub fn delete_branch_with(&self, name: &str, o: &crate::branch::DeleteOptions) -> Result<()> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        self.store().delete_branch_with(name, o)?;
        self.state().branches.lock().remove(name);
        Ok(())
    }

    /// Delete branch `name` only while it resolves to `expected_id`.
    pub fn delete_branch_with_id(
        &self,
        name: &str,
        expected_id: uuid::Uuid,
        o: &crate::branch::DeleteOptions,
    ) -> Result<()> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        self.store().delete_branch_with_id(name, expected_id, o)?;
        self.state().branches.lock().remove(name);
        Ok(())
    }

    /// Delete branch `name` atomically only while it still resolves to `expected_id` and
    /// has zero commits beyond its creation point under its own writer lock.
    pub fn delete_empty_branch_with_id(&self, name: &str, expected_id: uuid::Uuid) -> Result<()> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        self.store()
            .delete_empty_branch_with_id(name, expected_id)?;
        let mut branches = self.state().branches.lock();
        if branches
            .get(name)
            .is_some_and(|ds| ds.store().branch_id() == expected_id)
        {
            branches.remove(name);
        }
        Ok(())
    }

    /// The predicates whose cells never conflict in this dataset's merges.
    pub fn merge_exempt(&self) -> Result<Vec<oxrdf::NamedNode>> {
        self.store().merge_exempt()
    }

    /// Set the predicates whose cells never conflict in this dataset's merges.
    pub fn set_merge_exempt(
        &self,
        predicates: &[oxrdf::NamedNode],
    ) -> Result<Vec<oxrdf::NamedNode>> {
        self.store().set_merge_exempt(predicates)
    }

    /// Delete branch `name`, also with unmerged commits when `force`.
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        let _use = self
            .inner
            .reference
            .link
            .enter()
            .ok_or_else(|| crate::Error::invalid("the dataset is closed"))?;
        self.store().delete_branch(name, force)?;
        self.state().branches.lock().remove(name);
        Ok(())
    }

    /// A page of the commit graph of several branches, newest first (see
    /// [`Store::commit_graph`](crate::store::Store::commit_graph)).
    pub fn commit_graph(&self, o: &CommitGraphOptions) -> Result<CommitGraph> {
        self.store().commit_graph(o)
    }
}

/// The fraction of a relink that a stage message of the store marks.
fn relink_fraction(message: &str) -> Option<f32> {
    use crate::store::{RELINK_CATCHING_UP, RELINK_READING, RELINK_WRITING};
    [
        (RELINK_READING, 0.05),
        (RELINK_WRITING, 0.4),
        (RELINK_CATCHING_UP, 0.8),
    ]
    .into_iter()
    .find(|(stage, _)| message.starts_with(stage))
    .map(|(_, fraction)| fraction)
}

#[cfg(test)]
mod tests {
    use crate::Dataset;
    use crate::branch::{BranchOptions, MergeOutcome};

    #[test]
    fn relink_reports_the_fraction_of_each_stage() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path().join("db")).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:p> 1 }").unwrap();
        ds.store().compact().unwrap();
        ds.create_branch("dev", &BranchOptions::default()).unwrap();
        ds.branch("dev")
            .unwrap()
            .update("INSERT DATA { <urn:b> <urn:p> 2 }")
            .unwrap();
        ds.update("INSERT DATA { <urn:c> <urn:p> 3 }").unwrap();
        ds.store().compact().unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = seen.clone();
        let ctl = crate::task::Control {
            progress: crate::task::Progress::new(move |f, m| {
                record.lock().unwrap().push((f, m.to_string()))
            }),
            ..Default::default()
        };
        ds.relink_branch_with("dev", &Default::default(), &ctl)
            .unwrap();
        let seen = seen.lock().unwrap();
        let fractions: Vec<f32> = seen.iter().map(|(f, _)| *f).collect();
        assert!(fractions.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
        assert_eq!(fractions.first(), Some(&0.0));
        assert_eq!(fractions.last(), Some(&1.0));
        // each stage between the start and the end reports a fraction of its own
        let stages: Vec<f32> = fractions
            .iter()
            .copied()
            .filter(|f| *f > 0.0 && *f < 1.0)
            .collect();
        assert_eq!(stages, [0.05, 0.4, 0.8], "{seen:?}");
    }

    #[test]
    fn a_dataset_bound_to_a_branch() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path().join("db")).unwrap();
        ds.update("INSERT DATA { <urn:a> <urn:p> 1 }").unwrap();
        ds.create_branch("dev", &BranchOptions::default()).unwrap();
        let dev = ds.branch("dev").unwrap();
        dev.update("INSERT DATA { <urn:b> <urn:p> 2 }").unwrap();
        let count = |d: &Dataset| d.store().snapshot().len();
        assert_eq!((count(&ds), count(&dev)), (1, 2));
        assert!(matches!(
            ds.merge("dev", "main", &Default::default()).unwrap(),
            MergeOutcome::Merged(_)
        ));
        assert_eq!(count(&ds), 2);
        assert_eq!(ds.branches().unwrap().len(), 2);
        assert_eq!(ds.branch("main").unwrap().store().branch_name(), "main");
    }
}
