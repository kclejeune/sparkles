//! Request-scoped historical view preparation. No write or authority is granted here.
use super::*;
use crate::history::{At, HistoryOptions, ReadControl, ReadLimit, Resolved};

/// Where a pinned read starts: an open store, or a branch read without opening it.
enum PinnedSource<'a> {
    Resident(branching::BranchStore<'a>),
    Cold(uuid::Uuid),
}

impl Store {
    /// The retained ranges at a published head, without draining or waiting for the
    /// writer. The ranges can shrink after this call.
    #[doc(hidden)]
    pub fn published_history_ranges(
        &self,
        options: &crate::access::Preparation,
        max_memory_bytes: u64,
    ) -> Result<Vec<(u64, u64)>> {
        let limit = ReadLimit {
            options,
            memory: Some(max_memory_bytes),
            held: crate::history::READ_METADATA_BYTES,
        };
        if let Some(history) = &self.history {
            let history = limit.lock(history)?;
            let live = self.snapshot();
            let current = commit::generation_number(&live.generation.name);
            if !history.gens.contains_key(&current) {
                return Err(Error::WriterBusy);
            }
            return history.reconstructable_with(current, live.commit, &limit);
        }
        if let Some(memory) = &self.mem_history {
            let history = limit.lock(memory)?;
            return history.reconstructable_with(self.snapshot().commit, &limit);
        }
        let head = self.snapshot().commit;
        Ok(vec![(head, head)])
    }

    /// A bounded snapshot at a commit at or below the published head. It reads
    /// commit metadata without entering the writer, for orphan reconciliation.
    #[doc(hidden)]
    pub fn snapshot_at_published(
        &self,
        seq: u64,
        options: &crate::access::Preparation,
        max_memory_bytes: u64,
    ) -> Result<Arc<Snapshot>> {
        let capacity = self
            .opts
            .shared
            .as_ref()
            .map_or(self.opts.history_cache_bytes, |scope| {
                scope.caches.history().capacity()
            });
        let limit = ReadLimit {
            options,
            memory: Some(max_memory_bytes.min(capacity)),
            held: crate::history::READ_METADATA_BYTES,
        };
        let live = self.snapshot();
        let head = limit
            .lock(&self.catalog)?
            .get(live.commit)
            .ok_or(Error::WriterBusy)?;
        let at = At::Commit(seq);
        let resolved = self.resolve_in(&at, head, &limit)?;
        self.snapshot_at_resolved(&at, limit, resolved, live)
            .map(|(snapshot, _, _)| snapshot)
    }

    /// An unresolved time has no honest commit number after catalog pruning.
    pub(super) fn unresolved_time_limited(&self, ms: i64, limit: &ReadLimit<'_>) -> Result<Error> {
        self.unresolved_time_limited_mode(ms, limit, false)
    }

    pub(super) fn unresolved_time_limited_mode(
        &self,
        ms: i64,
        limit: &ReadLimit<'_>,
        committed_only: bool,
    ) -> Result<Error> {
        let head = if committed_only {
            self.snapshot().commit
        } else {
            match self.read_writer(limit)? {
                Some(w) => w.head.seq,
                None => {
                    limit.check(0)?;
                    self.snapshot().commit
                }
            }
        };
        let current = commit::generation_number(&self.snapshot().generation.name);
        let reconstructable = if let Some(history) = &self.history {
            limit
                .lock(history)?
                .reconstructable_with(current, head, limit)?
        } else if let Some(history) = &self.mem_history {
            limit.lock(history)?.reconstructable_with(head, limit)?
        } else {
            limit.check(16)?;
            vec![(head, head)]
        };
        limit.check(512)?;
        Ok(Error::HistoryGone(Box::new(crate::history::HistoryGone {
            message: format!(
                "{} cannot be resolved because its branch commit metadata is no longer retained",
                At::Time(ms)
            ),
            seq: None,
            at: Some(At::Time(ms)),
            head,
            snapshot: None,
            reconstructable,
            metadata: None,
        })))
    }

    /// Prove only the immutable fork clock. This never opens a parent Store or
    /// materializes its head just to decide whether time inheritance is legitimate.
    pub(super) fn origin_timestamp_limited(
        &self,
        commit: crate::branch::CommitRef,
        limit: &ReadLimit<'_>,
    ) -> Result<i64> {
        self.origin_timestamp_limited_mode(commit, limit, false)
    }

    pub(super) fn origin_timestamp_limited_mode(
        &self,
        mut commit: crate::branch::CommitRef,
        limit: &ReadLimit<'_>,
        committed_only: bool,
    ) -> Result<i64> {
        use branching::readonly::{OriginRead, Purpose};
        for _ in 0..1024 {
            limit.check(0)?;
            commit = self.owned_set()?.normalize_with(commit, limit)?;
            let resolve_store = |s: &Store, seq: u64| {
                if committed_only {
                    s.resolve_committed_limited(&At::Commit(seq), s.snapshot().commit, limit)
                } else {
                    s.resolve_under(&At::Commit(seq), limit)
                }
            };
            let result = if commit.branch_id == self.dataset_id() {
                resolve_store(self, commit.seq)
                    .map(|resolved| OriginRead::Clock(resolved.commit.timestamp_ms))
            } else {
                match self.readonly_branch_read_limited(
                    commit.branch_id,
                    &At::Commit(commit.seq),
                    Purpose::Clock,
                    limit,
                )? {
                    OriginRead::Resident(store) => resolve_store(store.as_ref(), commit.seq)
                        .map(|resolved| OriginRead::Clock(resolved.commit.timestamp_ms)),
                    value => Ok(value),
                }
            };
            match result {
                Ok(OriginRead::Clock(timestamp)) => {
                    limit.check(0)?;
                    return Ok(timestamp);
                }
                Ok(OriginRead::Inherited(parent)) => commit = parent,
                Err(error) => {
                    let Some(parent) = crate::branch::inherited_commit(&error) else {
                        return Err(error);
                    };
                    commit = parent;
                }
                _ => {
                    return Err(Error::Corrupt(
                        "fork clock lookup returned a data view".into(),
                    ));
                }
            }
        }
        Err(Error::invalid("fork clock has no acyclic retained origin"))
    }

    /// The writer lock for a read of the head, waited for under `limit`. `None` when its
    /// holder waits for application code, which may be waiting for this read.
    fn read_writer<C: crate::budgeted::Control>(
        &self,
        limit: &C,
    ) -> Result<Option<WriterLockGuard<'_>>> {
        if limit.no_wait() {
            return Ok(Some(self.wrap_writer_guard(limit.lock(&self.writer)?)));
        }
        if C::ACCOUNTS {
            limit.check(0)?;
        }
        if let Some(w) = self.try_lock_writer_mutex() {
            if C::ACCOUNTS {
                limit.check(0)?;
            }
            return Ok(Some(w));
        }
        loop {
            limit.check(0)?;
            if let Some(w) = self.try_lock_writer_mutex_for(std::time::Duration::from_millis(10)) {
                limit.check(0)?;
                return Ok(Some(w));
            }
            if self.check_writer_callbacks().is_err() {
                return Ok(None);
            }
        }
    }

    /// Read the settled head commit under `limit`, waiting for any pending group-commit
    /// fence under `limit`'s cancellation, deadline, and `no_wait` controls so historical
    /// reads never resolve against an unfenced pending head. While the write transaction
    /// waits for application code, the head is the latest published commit.
    fn head_under<C: crate::budgeted::Control>(&self, limit: &C) -> Result<CommitInfo> {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        let Some(mut w) = self.read_writer(limit)? else {
            return self.published_head_under(limit)?.ok_or(Error::WriterBusy);
        };
        if let Err(e) = self.finish_group(&mut w, |group| group.await_led_under(self, limit)) {
            limit.check(0)?;
            if limit.no_wait() && matches!(e, Error::WriterBusy) {
                return Err(e);
            }
        }
        Ok(w.head)
    }

    /// [`resolve`](Store::resolve) under `limit`. Under an accounting control, refuses an
    /// invalid snapshot name and takes the settled writer head under its control.
    pub(super) fn resolve_under<C: crate::budgeted::Control>(
        &self,
        at: &At,
        limit: &C,
    ) -> Result<Resolved> {
        if !C::ACCOUNTS {
            if !C::CHECKS {
                return self.resolve(at);
            }
            let head = self.head_under(limit)?;
            return self.resolve_in(at, head, limit);
        }
        if let At::Snapshot(name) = at
            && !crate::history::valid_name(name)
        {
            return Err(Error::invalid("invalid snapshot name"));
        }
        let head = self.head_under(limit)?;
        self.resolve_in(at, head, limit)
    }

    /// [`resolve_under`](Self::resolve_under) against an already-published committed
    /// snapshot sequence `head_seq`, without locking `self.writer`.
    pub(super) fn resolve_committed_limited(
        &self,
        at: &At,
        head_seq: u64,
        limit: &ReadLimit<'_>,
    ) -> Result<Resolved> {
        if let At::Snapshot(name) = at
            && !crate::history::valid_name(name)
        {
            return Err(Error::invalid("invalid snapshot name"));
        }
        self.resolve_in_seq(at, head_seq, limit)
    }

    pub(super) fn cache_limited_snapshot(
        history: &mut crate::history::HistoryState,
        mut snap: Snapshot,
        owner: u32,
        seq: u64,
        bytes: u64,
        end: wal::WalPoint,
        limit: &ReadLimit<'_>,
    ) -> Result<Arc<Snapshot>> {
        let retained = preparation_delta_bytes(&snap.delta).max(SHARED_SNAPSHOT_BYTES);
        limit.check(retained)?;
        if history.cache.len() == history.cache.capacity() {
            let next = history.cache.capacity().saturating_mul(2).max(1);
            let relocating = (history.cache.capacity().saturating_add(next) as u64)
                .saturating_mul(std::mem::size_of::<crate::history::Cached>() as u64);
            // Caching is optional. A request need not allocate a large shared cache
            // vector or evict unrelated entries merely to return its completed view.
            if retained.saturating_add(relocating) > limit.remaining() {
                limit.check(retained)?;
                return Ok(Arc::new(snap));
            }
            if history
                .cache
                .try_reserve_exact(next - history.cache.len())
                .is_err()
            {
                limit.check(retained)?;
                return Ok(Arc::new(snap));
            }
        }
        limit.check(retained)?;
        let hold = if bytes > 0 {
            caches::BudgetHold::new(history.budget.clone(), bytes)
        } else {
            None
        };
        if history.budget.over() || (bytes > 0 && hold.is_none()) {
            // Only the optional new entry is omitted. Existing cache capacity,
            // states and warm pins are not narrowed by this request.
            drop(hold);
            return Ok(Arc::new(snap));
        }
        snap.history_charge = hold;
        let snap = Arc::new(snap);
        history.cache.insert(
            0,
            crate::history::Cached {
                generation: owner,
                seq,
                snap: snap.clone(),
                bytes,
                end,
            },
        );
        Ok(snap)
    }

    pub(super) fn snapshot_pinned(
        &self,
        store: &Store,
        at: &At,
        options: &HistoryOptions,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid)> {
        let (snapshot, resolved, origin, _) =
            self.snapshot_pinned_mode(store, at, options, None, false)?;
        // The requested branch and selector can carry a different semantic
        // configuration from the branch that served the inherited RDF commit.
        let snapshot = if !matches!(at, At::Head) && self.configuration_activated() {
            let prep = options.temporary(crate::evidence::resolve::MEMORY_BYTES)?;
            let (pinned, _held) =
                self.pin_historical_evidence(store, at, resolved.commit.seq, snapshot, &prep)?;
            pinned
        } else {
            snapshot
        };
        Ok((snapshot, resolved, origin))
    }

    /// Origin-aware bounded counterpart of snapshot_at_with_branch.
    pub fn snapshot_at_with_branch_limited(
        &self,
        store: &Store,
        at: &At,
        options: &HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid)> {
        let (snapshot, resolved, origin, charge) =
            self.snapshot_at_with_branch_limited_charged(store, at, options, max_memory_bytes)?;
        let snapshot = if !matches!(at, At::Head) && self.configuration_activated() {
            let remaining = max_memory_bytes.saturating_sub(charge.total());
            let prep = options.temporary(remaining)?;
            let (pinned, _held) =
                self.pin_historical_evidence(store, at, resolved.commit.seq, snapshot, &prep)?;
            pinned
        } else {
            snapshot
        };
        Ok((snapshot, resolved, origin))
    }

    /// Like [`Self::snapshot_at_with_branch_limited`], also returning the snapshot's
    /// retained byte charge.
    pub fn snapshot_at_with_branch_limited_bytes(
        &self,
        store: &Store,
        at: &At,
        options: &HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid, u64)> {
        let (snapshot, resolved, origin, charge) =
            self.snapshot_at_with_branch_limited_charged(store, at, options, max_memory_bytes)?;
        Ok((snapshot, resolved, origin, charge.total()))
    }

    pub(crate) fn snapshot_at_with_branch_limited_charged(
        &self,
        store: &Store,
        at: &At,
        options: &HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid, SnapshotCharge)> {
        self.snapshot_at_with_branch_limited_charged_mode(
            store,
            at,
            options,
            max_memory_bytes,
            false,
        )
    }

    pub(crate) fn snapshot_at_with_branch_limited_charged_mode(
        &self,
        store: &Store,
        at: &At,
        options: &HistoryOptions,
        max_memory_bytes: u64,
        committed_only: bool,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid, SnapshotCharge)> {
        let limit = ReadLimit {
            options,
            memory: Some(max_memory_bytes),
            held: crate::history::READ_METADATA_BYTES,
        };
        limit.check(0)?;
        if self.owner_dataset_id() != store.owner_dataset_id() {
            return Err(Error::invalid(
                "the pinned branch belongs to a different dataset family",
            ));
        }
        self.snapshot_pinned_mode(store, at, options, Some(max_memory_bytes), committed_only)
    }

    pub(super) fn snapshot_at_prepared(
        &self,
        logical: &Store,
        at: &At,
        preparation: &crate::access::Preparation,
        memory: u64,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid, SnapshotCharge)> {
        if self.is_branch()
            || self.owner_dataset_id() != logical.owner_dataset_id()
            || !Arc::ptr_eq(&self.family, &logical.family)
        {
            return Err(Error::invalid(
                "physical selection requires the actual owning main Store",
            ));
        }
        self.snapshot_pinned_mode(logical, at, preparation, Some(memory), false)
    }

    /// The state of the branch whose identity is `branch` at `at`, within
    /// `max_memory_bytes`, through this dataset's main store. `branch` is the dataset
    /// id for `main` or the id of a listed branch, so a renamed branch keeps resolving
    /// and a recreated name never does. A cold branch is read without opening its
    /// store. A commit at or below the branch's starting point, or its starting commit
    /// after the branch dropped its own copy, is read from the upstream that serves it,
    /// and the returned id names that serving branch. The read follows the same exact
    /// selector, origin and budget rules as
    /// [`snapshot_at_with_branch_limited`](Self::snapshot_at_with_branch_limited).
    /// A deleted, retired or unknown branch is `no-such-branch`. This grants no access:
    /// callers apply their caller's graph policy to the returned physical snapshot.
    pub fn snapshot_of_branch_limited(
        &self,
        branch: uuid::Uuid,
        at: &At,
        options: &HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid)> {
        let (snapshot, resolved, origin, _) =
            self.snapshot_of_branch_limited_charged(branch, at, options, max_memory_bytes)?;
        Ok((snapshot, resolved, origin))
    }

    pub(crate) fn snapshot_of_branch_limited_charged(
        &self,
        branch: uuid::Uuid,
        at: &At,
        options: &HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid, SnapshotCharge)> {
        let limit = ReadLimit {
            options,
            memory: Some(max_memory_bytes),
            held: crate::history::READ_METADATA_BYTES,
        };
        limit.check(0)?;
        if self.is_branch() {
            return Err(crate::branch::invalid_branch(
                "a branch is resolved through the dataset's main store",
            ));
        }
        let (snapshot, resolved, origin, mut charge) = if branch == self.dataset_id() {
            self.snapshot_from_limited(
                PinnedSource::Resident(branching::BranchStore::Main(self)),
                at,
                options,
                max_memory_bytes,
            )?
        } else {
            self.listed_with(branch, &limit)?;
            let read = self.snapshot_from_limited(
                PinnedSource::Cold(branch),
                at,
                options,
                max_memory_bytes,
            )?;
            // A branch deleted while it was read no longer names this state.
            self.listed_with(branch, &limit)?;
            read
        };
        let snapshot = if !matches!(at, At::Head) && self.configuration_activated() {
            let remaining = max_memory_bytes.saturating_sub(charge.total());
            let prep = options.temporary(remaining)?;
            let (pinned, held) = self.pin_historical_evidence_for_branch(
                branch,
                at,
                resolved.commit.seq,
                snapshot,
                &prep,
            )?;
            charge.delta_bytes = charge.delta_bytes.saturating_add(held.bytes());
            pinned
        } else {
            snapshot
        };
        Ok((snapshot, resolved, origin, charge))
    }

    /// Read a commit from a cold or retired ancestor branch already proven to lie in the
    /// caller's branch lineage.
    pub(super) fn snapshot_of_origin_branch_limited_charged(
        &self,
        branch: uuid::Uuid,
        at: &At,
        options: &HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid, SnapshotCharge)> {
        if self.is_branch() {
            return Err(crate::branch::invalid_branch(
                "a branch is resolved through the dataset's main store",
            ));
        }
        if branch == self.dataset_id() {
            return self.snapshot_from_limited(
                PinnedSource::Resident(branching::BranchStore::Main(self)),
                at,
                options,
                max_memory_bytes,
            );
        }
        self.snapshot_from_limited(PinnedSource::Cold(branch), at, options, max_memory_bytes)
    }

    fn snapshot_pinned_mode(
        &self,
        store: &Store,
        at: &At,
        options: &dyn ReadControl,
        memory: Option<u64>,
        committed_only: bool,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid, SnapshotCharge)> {
        self.snapshot_from_mode(
            PinnedSource::Resident(branching::BranchStore::Main(store)),
            at,
            options,
            memory,
            committed_only,
        )
    }

    fn snapshot_from_limited(
        &self,
        start: PinnedSource<'_>,
        at: &At,
        options: &dyn ReadControl,
        memory: u64,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid, SnapshotCharge)> {
        self.snapshot_from_mode(start, at, options, Some(memory), false)
    }

    fn snapshot_from_mode(
        &self,
        start: PinnedSource<'_>,
        at: &At,
        options: &dyn ReadControl,
        memory: Option<u64>,
        committed_only: bool,
    ) -> Result<(Arc<Snapshot>, Resolved, uuid::Uuid, SnapshotCharge)> {
        use PinnedSource as Source;
        use branching::readonly::OriginRead;
        let memory = memory.map(|bytes| bytes.min(self.history_cache_capacity()));
        let limit = ReadLimit {
            options,
            memory,
            held: memory.map_or(0, |_| crate::history::READ_METADATA_BYTES),
        };
        let mut selected = start;
        let mut inherited = None;
        let mut hops = 0usize;
        loop {
            limit.check(0)?;
            if hops >= 1024 {
                return Err(Error::invalid(
                    "inherited history has no acyclic retained origin",
                ));
            }
            let requested = inherited.as_ref().unwrap_or(at);
            let (id, result) = match &selected {
                Source::Resident(store) => (
                    store.branch_id(),
                    store
                        .snapshot_at_inner_mode(requested, options, memory, committed_only)
                        .map(|(snapshot, resolved, charge)| {
                            OriginRead::View(snapshot, resolved, charge)
                        }),
                ),
                Source::Cold(id) => (
                    *id,
                    self.readonly_branch_snapshot_limited(*id, requested, &limit),
                ),
            };
            let outcome = match result {
                Ok(outcome) => outcome,
                Err(error) => {
                    let Some(commit) = crate::branch::inherited_commit(&error) else {
                        return Err(error);
                    };
                    drop(error);
                    OriginRead::Inherited(commit)
                }
            };
            match outcome {
                OriginRead::View(snapshot, resolved, charge) => {
                    limit.check(0)?;
                    return Ok((snapshot, resolved, id, charge));
                }
                OriginRead::Resident(store) => {
                    selected = Source::Resident(branching::BranchStore::Other(store))
                }
                OriginRead::Clock(_)
                | OriginRead::Configuration { .. }
                | OriginRead::Pin { .. } => {
                    return Err(Error::Corrupt(
                        "snapshot lookup returned only a fork clock".into(),
                    ));
                }
                OriginRead::Inherited(commit) => {
                    if let At::Time(ms) = at {
                        let fork =
                            self.origin_timestamp_limited_mode(commit, &limit, committed_only)?;
                        if *ms >= fork {
                            return match &selected {
                                Source::Resident(store) => Err(store
                                    .unresolved_time_limited_mode(*ms, &limit, committed_only)?),
                                Source::Cold(id) => match self.readonly_branch_read_limited(
                                    *id,
                                    at,
                                    branching::readonly::Purpose::TimeGone(*ms),
                                    &limit,
                                ) {
                                    Err(error) => Err(error),
                                    Ok(OriginRead::Resident(store)) => Err(store
                                        .unresolved_time_limited_mode(
                                            *ms,
                                            &limit,
                                            committed_only,
                                        )?),
                                    _ => Err(Error::Corrupt(
                                        "missing branch time produced a data view".into(),
                                    )),
                                },
                            };
                        }
                    }
                    hops += 1;
                    let owner = self.owned_set()?.normalize_with(commit, &limit)?;
                    selected = if owner.branch_id == self.dataset_id() {
                        Source::Resident(branching::BranchStore::Main(self))
                    } else {
                        Source::Cold(owner.branch_id)
                    };
                    if !matches!(at, At::Time(_)) {
                        inherited = Some(At::Commit(owner.seq));
                    }
                }
            }
        }
    }
}

/// Conservative per-request handle and header charge for retaining a reference to an
/// already-resident shared live or cached snapshot without copying its delta storage.
pub(crate) const SHARED_SNAPSHOT_BYTES: u64 = 4096;

/// Retained preparation charge for a snapshot returned by a bounded read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SnapshotCharge {
    /// Delta or shared-handle bytes the caller retains: [`SHARED_SNAPSHOT_BYTES`] for a
    /// shared live or cache-budgeted snapshot. A private replay or an in-memory
    /// historical snapshot charges `preparation_delta_bytes(&delta)` with
    /// [`SHARED_SNAPSHOT_BYTES`] as a minimum.
    pub(crate) delta_bytes: u64,
    /// Non-live sealed generation bytes retained by a cold or sealed historical snapshot
    /// (`0` when the snapshot shares the store's live generation).
    pub(crate) generation_bytes: u64,
}

impl SnapshotCharge {
    pub(crate) const fn shared() -> Self {
        Self {
            delta_bytes: SHARED_SNAPSHOT_BYTES,
            generation_bytes: 0,
        }
    }

    pub(crate) fn total(self) -> u64 {
        self.delta_bytes.saturating_add(self.generation_bytes)
    }
}

// The cache's 448-byte/quad estimate is not an allocation bound: even a one-key
// KeySet leaf reserves 65 keys. Bounded reads include sparse root capacity, the
// predicate map, and the eighth `reifiers_ins` tree. Leaves rebalance below 16 keys and
// branches below eight children; 256 bytes per key plus 8 KiB per tree conservatively
// covers retained node/vector capacity, Arc headers, and the per-predicate persistent map.
pub(super) fn preparation_delta_bytes(delta: &Delta) -> u64 {
    let quads = delta.inserts().saturating_add(delta.deletes()) as u64;
    let reifiers = delta.reifiers_ins.len() as u64;
    if quads == 0 && reifiers == 0 {
        return 0;
    }
    let base = quads.saturating_mul(2048).saturating_add(128 << 10);
    if reifiers == 0 {
        base
    } else {
        base.saturating_add(reifiers.saturating_mul(256))
            .saturating_add(8 << 10)
    }
}

// Mutation may copy/split paths in the seven insertion/deletion trees plus up to two
// keys in `reifiers_ins`. Count their transient storage while both the seed and working
// state remain live.
pub(super) fn preparation_mutation_bytes(delta: &Delta) -> u64 {
    let quads = (delta.inserts().saturating_add(delta.deletes()) as u64).saturating_add(1);
    let reifiers = (delta.reifiers_ins.len() as u64).saturating_add(2);
    let perm_levels = u64::from(quads.ilog2()) / 3 + 2;
    let reifier_levels = u64::from(reifiers.ilog2()) / 3 + 2;
    preparation_delta_bytes(delta)
        .saturating_add(2048 + 512)
        .saturating_add(perm_levels.saturating_mul(64 << 10))
        .saturating_add(reifier_levels.saturating_mul(16 << 10))
        .max(144 << 10)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    #[test]
    fn inherited_name_read_wait_is_interruptible() {
        let root = tempfile::tempdir().unwrap();
        let owner = Arc::new(Store::open(root.path(), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &owner,
            "INSERT DATA { <urn:a> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        owner.create_branch("dev", &Default::default()).unwrap();
        let branch = owner
            .owned_set()
            .unwrap()
            .open_store(owner.branch_id_of("dev").unwrap())
            .unwrap();
        let held = branch.branching.name.write();
        let read = branch.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            send.send(read.snapshot_at_limited(
                &At::Commit(0),
                &HistoryOptions {
                    cancel: Some(signal),
                    deadline: None,
                },
                2 << 20,
            ))
            .unwrap();
        });
        std::thread::sleep(Duration::from_millis(30));
        cancel.store(true, Ordering::Relaxed);
        let result = receive.recv_timeout(Duration::from_secs(1));
        drop(held);
        task.join().unwrap();
        assert!(matches!(result, Ok(Err(Error::Cancelled))));
    }

    /// The same wait on a branch's starting commit whose own state was collected, which
    /// the read follows to the upstream.
    #[test]
    fn inherited_name_read_wait_at_a_collected_start_is_interruptible() {
        let root = tempfile::tempdir().unwrap();
        let owner = Arc::new(Store::open(root.path(), StoreOptions::default()).unwrap());
        let update = |s: &Store, n: u64| {
            crate::sparql::update::update(
                s,
                &format!("INSERT DATA {{ <urn:a> <urn:p> {n} }}"),
                &Default::default(),
            )
            .unwrap();
        };
        update(&owner, 1);
        owner.create_branch("dev", &Default::default()).unwrap();
        let start = owner.head_commit().seq;
        let branch = owner
            .owned_set()
            .unwrap()
            .open_store(owner.branch_id_of("dev").unwrap())
            .unwrap();
        for n in 0..3 {
            update(&branch, 10 + n);
            branch.compact().unwrap();
        }
        let o = HistoryOptions::default();
        assert!(matches!(
            branch.snapshot_at_limited(&At::Commit(start), &o, 2 << 20),
            Err(ref e) if crate::branch::inherited_commit(e).is_some()
        ));
        let held = branch.branching.name.write();
        let read = branch.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            send.send(read.snapshot_at_limited(
                &At::Commit(start),
                &HistoryOptions {
                    cancel: Some(signal),
                    deadline: None,
                },
                2 << 20,
            ))
            .unwrap();
        });
        std::thread::sleep(Duration::from_millis(30));
        cancel.store(true, Ordering::Relaxed);
        let result = receive.recv_timeout(Duration::from_secs(1));
        drop(held);
        task.join().unwrap();
        assert!(matches!(result, Ok(Err(Error::Cancelled))));
    }

    #[test]
    fn historical_vocabulary_length_wait_observes_deadline() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(root.path(), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:a> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:b> <urn:p> 2 }",
            &Default::default(),
        )
        .unwrap();
        let snapshot = store.snapshot();
        let held = snapshot.generation.dvocab.write_guard_for_test();
        let read = store.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            send.send(read.snapshot_at_limited(
                &At::Commit(1),
                &HistoryOptions {
                    cancel: None,
                    deadline: Some(Instant::now() + Duration::from_millis(40)),
                },
                2 << 20,
            ))
            .unwrap();
        });
        let result = receive.recv_timeout(Duration::from_secs(1));
        drop(held);
        task.join().unwrap();
        assert!(matches!(result, Ok(Err(Error::Timeout))));
    }

    #[test]
    fn controlled_ranges_agree_with_sorted_interval_union() {
        let options = HistoryOptions::default();
        let limit = ReadLimit {
            options: &options,
            memory: Some(4 << 20),
            held: 0,
        };
        let ranges: Vec<_> = (0..10_000)
            .map(|n| ((n * 7919) % 50_000, (n * 7919) % 50_000 + n % 7))
            .collect();
        let mut sorted = ranges.clone();
        sorted.sort_unstable();
        let mut expected: Vec<(u64, u64)> = Vec::new();
        for (begin, end) in sorted {
            if let Some(last) = expected.last_mut()
                && begin <= last.1.saturating_add(1)
            {
                last.1 = last.1.max(end);
            } else {
                expected.push((begin, end));
            }
        }
        assert_eq!(
            crate::history::merge_ranges(ranges.iter().copied(), &limit).unwrap(),
            expected
        );
        assert_eq!(
            crate::history::merge_ranges(ranges.into_iter(), &crate::budgeted::Unlimited).unwrap(),
            expected
        );
        // single commits with duplicates and neighbours, as an in-memory history keeps
        // them, merge as the deduplicated runs of consecutive commits
        let seqs: Vec<u64> = (0..1_000)
            .map(|n| (n * 31) % 1_500)
            .chain([0, 1, 31, 31, 32])
            .collect();
        let mut unique = seqs.clone();
        unique.sort_unstable();
        unique.dedup();
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for s in unique {
            match runs.last_mut() {
                Some(last) if s == last.1 + 1 => last.1 = s,
                _ => runs.push((s, s)),
            }
        }
        for merged in [
            crate::history::merge_ranges(seqs.iter().map(|&s| (s, s)), &limit).unwrap(),
            crate::history::merge_ranges(seqs.iter().map(|&s| (s, s)), &crate::budgeted::Unlimited)
                .unwrap(),
        ] {
            assert_eq!(merged, runs);
        }
        let low = ReadLimit {
            memory: Some(1024),
            ..limit
        };
        assert!(matches!(
            crate::history::merge_ranges((0..10_000).map(|n| (n * 2, n * 2)), &low),
            Err(Error::BudgetExceeded(_))
        ));
    }

    #[test]
    fn selector_writer_wait_can_be_cancelled() {
        let store = Arc::new(Store::in_memory(StoreOptions::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let options = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline: None,
        };
        let held = store.writer.lock();
        let read = store.clone();
        let started = Arc::new(std::sync::Barrier::new(2));
        let waiting = started.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            waiting.wait();
            send.send(read.snapshot_at_limited(&At::Head, &options, 1 << 20))
                .unwrap();
        });
        started.wait();
        std::thread::sleep(Duration::from_millis(30));
        cancel.store(true, Ordering::Relaxed);
        let result = receive.recv_timeout(Duration::from_secs(1));
        drop(held);
        task.join().unwrap();
        assert!(matches!(result, Ok(Err(Error::Cancelled))));
    }

    /// A capped read takes the published head while the transaction waits for
    /// application code, and still reports its own cancellation first.
    #[test]
    fn selector_does_not_wait_for_a_transaction_that_waits_for_a_callback() {
        let store = Store::in_memory(StoreOptions::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let options = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline: None,
        };
        let held = store.writer.lock();
        store.writer_callbacks.fetch_add(1, Ordering::SeqCst);
        for at in [At::Head, At::Commit(0)] {
            store.snapshot_at_limited(&at, &options, 1 << 20).unwrap();
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            store.snapshot_at_limited(&At::Head, &options, 1 << 20),
            Err(Error::Cancelled)
        ));
        store.writer_callbacks.fetch_sub(1, Ordering::SeqCst);
        drop(held);
    }

    /// The wait for the catalog that tells the published head keeps the read's controls.
    #[test]
    fn the_published_head_is_read_under_the_controls_of_the_read() {
        for capped in [true, false] {
            for by_deadline in [true, false] {
                let store = Arc::new(Store::in_memory(StoreOptions::default()));
                let cancel = Arc::new(AtomicBool::new(false));
                let options = HistoryOptions {
                    cancel: Some(cancel.clone()),
                    deadline: by_deadline.then(|| Instant::now() + Duration::from_millis(200)),
                };
                let held = store.writer.lock();
                store.writer_callbacks.fetch_add(1, Ordering::SeqCst);
                let catalog = store.catalog.lock();
                let read = store.clone();
                let (send, receive) = std::sync::mpsc::channel();
                let task = std::thread::spawn(move || {
                    let result = if capped {
                        read.snapshot_at_limited(&At::Head, &options, 1 << 20)
                            .map(drop)
                    } else {
                        read.snapshot_at(&At::Head, &options).map(drop)
                    };
                    send.send(result).unwrap();
                });
                std::thread::sleep(Duration::from_millis(100));
                if !by_deadline {
                    cancel.store(true, Ordering::Relaxed);
                }
                let result = receive.recv_timeout(Duration::from_secs(5));
                drop(catalog);
                store.writer_callbacks.fetch_sub(1, Ordering::SeqCst);
                drop(held);
                task.join().unwrap();
                assert!(matches!(
                    (by_deadline, result),
                    (true, Ok(Err(Error::Timeout))) | (false, Ok(Err(Error::Cancelled)))
                ));
            }
        }
    }

    #[test]
    fn history_lock_wait_observes_deadline() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(root.path(), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:a> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:b> <urn:p> 2 }",
            &Default::default(),
        )
        .unwrap();
        let held = store.history.as_ref().unwrap().lock();
        let read = store.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            send.send(read.snapshot_at_limited(
                &At::Commit(1),
                &HistoryOptions {
                    cancel: None,
                    deadline: Some(Instant::now() + Duration::from_millis(40)),
                },
                1 << 20,
            ))
            .unwrap();
        });
        let result = receive.recv_timeout(Duration::from_secs(1));
        drop(held);
        task.join().unwrap();
        assert!(matches!(result, Ok(Err(Error::Timeout))));
    }

    #[test]
    fn uncapped_replay_checks_control_after_materialize_before_caching() {
        struct CancelOn {
            checks: std::sync::atomic::AtomicUsize,
            cancel_at: usize,
        }
        impl ReadControl for CancelOn {
            fn check_read(&self) -> Result<()> {
                let n = self.checks.fetch_add(1, Ordering::Relaxed) + 1;
                if n >= self.cancel_at {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            }

            fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
                crate::access::Preparation::new(crate::task::Control::none(), memory_bytes)
            }
        }

        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path(), StoreOptions::default()).unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:a> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:b> <urn:p> 2 }",
            &Default::default(),
        )
        .unwrap();
        // Check 1 is entry, check 2 is controlled `resolve_in_seq`, checks 3 and 4 are
        // locking history (before and after try_lock_for), checks 5 to 8 lock the flight
        // table for the lookup and the registration, and check 9 is the post-materialize
        // check before stats updates and caching.
        let control = CancelOn {
            checks: std::sync::atomic::AtomicUsize::new(0),
            cancel_at: 9,
        };
        let result = store.snapshot_at_inner(&At::Commit(1), &control, None);
        assert!(
            matches!(result, Err(Error::Cancelled)),
            "expected post-materialize cancellation, got {:?} (checks={})",
            result.err(),
            control.checks.load(Ordering::Relaxed)
        );
        let history = store.history.as_ref().unwrap().lock();
        assert_eq!(history.misses, 1);
        assert_eq!(history.materializations, 0);
        assert!(history.cache.is_empty());
    }

    #[test]
    fn historical_reifier_replay_dvocab_wait_observes_cancel_and_no_wait() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(root.path(), StoreOptions::default()).unwrap());
        let reifies = crate::reifiers::RDF_REIFIES;
        crate::sparql::update::update(
            &store,
            &format!(
                "INSERT DATA {{ GRAPH <urn:g> {{ <urn:c1> <{reifies}> <<( <urn:e1> <urn:p> <urn:o1> )>> }} }}"
            ),
            &Default::default(),
        )
        .unwrap();
        crate::sparql::update::update(
            &store,
            &format!(
                "INSERT DATA {{ GRAPH <urn:g> {{ <urn:c2> <{reifies}> <<( <urn:e2> <urn:p> <urn:o2> )>> }} }}"
            ),
            &Default::default(),
        )
        .unwrap();
        let snapshot = store.snapshot();
        // Hold dvocab write lock and call apply_forward directly with a ReadLimit to ensure
        // reifier triple-term hashing acquires dvocab through controlled read_lock.
        let held = snapshot.generation.dvocab.write_guard_for_test();
        let wal_path = snapshot.generation.dir.as_ref().unwrap().join("wal.log");
        let end = super::super::wal::WalPoint {
            seq: snapshot.commit,
            offset: std::fs::metadata(&wal_path).unwrap().len(),
        };
        let start = super::super::wal::WalPoint { seq: 0, offset: 0 };
        let generation = snapshot.generation.clone();
        let cache = snapshot.cache.clone();

        // 1. Cancellation while dvocab write lock is held.
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let gen_clone = generation.clone();
        let cache_clone = cache.clone();
        let wal_clone = wal_path.clone();
        let task = std::thread::spawn(move || {
            let options = HistoryOptions {
                cancel: Some(signal),
                deadline: None,
            };
            let limit = ReadLimit {
                options: &options,
                memory: Some(4 << 20),
                held: 0,
            };
            let mut delta = Delta::default();
            let res = super::super::wal::apply_forward(
                &wal_clone,
                &gen_clone,
                &cache_clone,
                &mut delta,
                start,
                end,
                &limit,
            );
            send.send(res).unwrap();
        });
        std::thread::sleep(Duration::from_millis(30));
        cancel.store(true, Ordering::Relaxed);
        let result = receive.recv_timeout(Duration::from_secs(1));
        assert!(matches!(result, Ok(Err(Error::Cancelled))));
        drop(held);
        task.join().unwrap();

        // 2. no_wait refuses immediately while dvocab write lock is held.
        struct NoWaitControl;
        impl ReadControl for NoWaitControl {
            fn check_read(&self) -> Result<()> {
                Ok(())
            }
            fn no_wait(&self) -> bool {
                true
            }
            fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
                crate::access::Preparation::new(crate::task::Control::none(), memory_bytes)
            }
        }
        let held = snapshot.generation.dvocab.write_guard_for_test();
        let control = NoWaitControl;
        let limit = ReadLimit {
            options: &control,
            memory: Some(4 << 20),
            held: 0,
        };
        let mut delta = Delta::default();
        let err = super::super::wal::apply_forward(
            &wal_path,
            &generation,
            &cache,
            &mut delta,
            start,
            end,
            &limit,
        )
        .unwrap_err();
        drop(held);
        assert!(
            err.to_string().contains("no_wait"),
            "expected no_wait refusal, got {err}"
        );
    }

    #[test]
    fn preparation_delta_and_mutation_bounds_cover_reifier_tree_splits() {
        let store = Store::in_memory(StoreOptions::default());
        let reifies = crate::reifiers::RDF_REIFIES;
        // Seed one completely full 64-key leaf (32 distinct two-key reifiers) so the next
        // two-key insert with a live cloned seed deterministically splits the leaf and
        // grows `reifiers_ins` from depth 1 to depth 2.
        let mut data = String::from("INSERT DATA { GRAPH <urn:g> {");
        for i in 0..32u32 {
            data.push_str(&format!(
                " <urn:c{i}> <{reifies}> <<( <urn:s{i}> <urn:p> <urn:o{i}> )>> ."
            ));
        }
        data.push_str(" } }");
        crate::sparql::update::update(&store, &data, &Default::default()).unwrap();
        let seed = store.snapshot();
        assert_eq!(seed.delta.reifiers_ins.len(), 64);
        assert_eq!(seed.delta.reifiers_ins.depth(), 1);

        let before_mutation = preparation_mutation_bytes(&seed.delta);
        crate::sparql::update::update(
            &store,
            &format!(
                "INSERT DATA {{ GRAPH <urn:g> {{ <urn:c32> <{reifies}> <<( <urn:s32> <urn:p> <urn:o32> )>> }} }}"
            ),
            &Default::default(),
        )
        .unwrap();
        let after = store.snapshot();
        assert_eq!(after.delta.reifiers_ins.len(), 66);
        assert_eq!(
            after.delta.reifiers_ins.depth(),
            2,
            "65th key must split the full 64-key leaf into a depth-2 tree"
        );
        // Keep `seed` live while measuring unshared nodes copied/split in `after.delta`.
        let (unshared, _) = after.delta.unshared_bytes(|| Ok(())).unwrap();
        assert!(
            unshared <= before_mutation,
            "unshared={unshared} exceeded preparation_mutation_bytes={before_mutation}"
        );
        assert!(
            preparation_delta_bytes(&after.delta) > preparation_delta_bytes(&seed.delta),
            "retained delta estimate must grow with reifiers_ins"
        );
        // Compare against an identical-quad-count delta with no reifiers.
        let plain = Store::in_memory(StoreOptions::default());
        let mut plain_data = String::from("INSERT DATA { GRAPH <urn:g> {");
        for i in 0..33u32 {
            plain_data.push_str(&format!(" <urn:c{i}> <urn:plain> <urn:v{i}> ."));
        }
        plain_data.push_str(" } }");
        crate::sparql::update::update(&plain, &plain_data, &Default::default()).unwrap();
        let plain_snap = plain.snapshot();
        assert_eq!(after.delta.inserts(), plain_snap.delta.inserts());
        assert!(
            preparation_delta_bytes(&after.delta) > preparation_delta_bytes(&plain_snap.delta),
            "claim delta should charge more than equal-quad non-claim delta"
        );
        assert!(
            super::super::delta_bytes(&after.delta) > super::super::delta_bytes(&plain_snap.delta),
            "delta_bytes should charge reifiers_ins"
        );
        drop(seed);
    }
}
