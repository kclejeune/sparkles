//! Private generations over the immutable index of a live one, for states that no commit
//! publishes: the candidate of a write preview, and the state an entailment analysis
//! updates in place of a copy.
//!
//! A fork shares the base index, the persistent delta nodes and the bodies of the
//! vocabulary keys, so its cost is the entries of the delta vocabulary and the changes
//! made on it, never the quads of the state. The first entries of a delta vocabulary are
//! append-only while a snapshot reaches them, so they are read without the writer.

use super::*;
use crate::guard::WriteOptions;
use crate::preview::{DryRun, PreviewStates};

/// The bytes one change of an overlay takes beside the nodes of the delta: its entry in
/// the transaction's log, whose vector can have twice the room it needs, and the copies
/// that the change feed and the history of an in-memory store keep.
pub(super) const CHANGE_BYTES: u64 = 4 * std::mem::size_of::<(u8, [Id; 4])>() as u64;

/// The account of an overlay's delta. Its nodes are shared with another state until a
/// change copies them, so the number of quads says nothing of what the overlay holds.
/// Nothing is taken off again: the store's history can keep the nodes a later change
/// replaces.
pub(super) struct Allocated {
    /// the estimate of the delta that the overlay started from
    shared: u64,
    own: AtomicU64,
    /// the rows of a comparison that wait beside the transaction they are applied to
    staged: AtomicU64,
}

impl Allocated {
    pub(super) fn add(&self, bytes: u64) {
        self.own.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn bytes(&self) -> u64 {
        self.shared
            .saturating_add(self.own.load(Ordering::Relaxed))
            .saturating_add(self.staged.load(Ordering::Relaxed))
    }
}

/// The candidate of a dry run, taken while its transaction still holds the writer. The
/// transaction's own terms are the only entries that its rollback removes, so they are
/// all that has to be read before the writer is released.
pub(super) struct PendingCandidate {
    before: Arc<Snapshot>,
    after: Snapshot,
    /// the entries of the delta vocabulary that outlive the rollback
    kept: u64,
    /// the keys of the transaction's own terms, in id order
    own: Vec<Arc<[u8]>>,
    /// the quads the transaction logged
    changes: u64,
    limit: Option<u64>,
    control: WriteOptions,
}

/// The cancellation and deadline of `o`, for work that outlives its transaction.
fn controls(o: &WriteOptions) -> WriteOptions {
    WriteOptions {
        cancel: o.cancel.clone(),
        cancellation: o.cancellation.clone(),
        deadline: o.deadline,
        ..Default::default()
    }
}

impl WriteTxn<'_> {
    /// Take what [`PendingCandidate::detach`] needs from this dry run. The view and its
    /// delta are persistent clones, so the work is proportional to the transaction.
    pub(super) fn pending_candidate(&self, dr: &DryRun) -> PendingCandidate {
        let mut after = self.view();
        after.commit = self.guard.head.seq;
        // The candidate carries no index views, which would name the live generation.
        after.text = None;
        after.geo = None;
        after.index_failures = None;
        // A detached view of this family's candidate is not a state any branch holds.
        after.dataset_id = self.store.owner_dataset_id();
        after.origin_branch_id = uuid::Uuid::nil();
        let kept = self.mark.entries();
        PendingCandidate {
            before: self.base.clone(),
            after,
            kept,
            own: self.base.generation.dvocab.tail(kept),
            changes: self.log.len() as u64,
            limit: dr.state_max_memory,
            control: controls(&self.opts),
        }
    }
}

impl PendingCandidate {
    /// Give the candidate a vocabulary of its own. The caller has rolled the transaction
    /// back and released the writer, so other writes proceed meanwhile.
    pub(super) fn detach(self, store: &Store) -> Result<PreviewStates> {
        store.failpoint("preview-detach");
        self.control.check()?;
        let live = &self.before.generation;
        let bytes = live
            .dvocab
            .fork_with_tail_bytes(self.kept, &self.own)
            // the rows of the changes, which leaves can keep in storage they share
            .saturating_add(self.changes.saturating_mul(DELTA_QUAD_BYTES))
            // and the nodes, of which one change can fill little and allocate many
            .saturating_add(
                self.after
                    .delta
                    .bytes_beside(&self.before.delta, || self.control.check())?,
            );
        if let Some(limit) = self.limit.filter(|limit| bytes > *limit) {
            let h = crate::error::human_bytes;
            return Err(Error::StorageFull(format!(
                "the previewed state would take about {}, over its limit of {}",
                h(bytes),
                h(limit)
            )));
        }
        let dvocab = live
            .dvocab
            .fork_with_tail(self.kept, &self.own, || self.control.check())?;
        let generation = Generation::memory_fork(live, dvocab, self.kept);
        let mut after = self.after;
        after.dvocab_len = generation.dvocab.len();
        after.generation = Arc::new(generation);
        // A vocabulary without entries is forked without a step that polls.
        self.control.check()?;
        Ok(PreviewStates {
            before: self.before,
            after: Arc::new(after),
        })
    }
}

/// Whether the ids of the deltas of `a` and `b` name the same terms, so that their quads
/// compare as ids: both states are of one generation, or of a generation and its fork,
/// and one of them reaches no term added after the fork. The ids that only the other
/// state uses are then unknown to the first.
fn shares_ids(a: &Snapshot, b: &Snapshot) -> bool {
    let (ga, gb) = (&a.generation, &b.generation);
    if Arc::ptr_eq(ga, gb) {
        return true;
    }
    let forked = |fork: &Generation, base: &Arc<Generation>| {
        fork._base
            .as_ref()
            .is_some_and(|from| Arc::ptr_eq(from, base))
            .then_some(fork.forked_at)
    };
    forked(gb, ga)
        .or_else(|| forked(ga, gb))
        .is_some_and(|shared| a.dvocab_len.min(b.dvocab_len) <= shared)
}

impl Store {
    /// An isolated writable memory store that holds `from` at `from`'s own commit, and
    /// `to`'s quads of the graphs `to_graphs` at the next one, with the state of the
    /// first. `from_graphs` are the ids of the same graphs in `from`. Quads of other
    /// graphs stay as `from` has them.
    ///
    /// The store shares the index, the delta and the term bodies of `from`, and
    /// `options.max_memory_bytes` and `parent` bound and charge only what it adds to
    /// them. States of one generation, or of a write preview and its base, compare
    /// through their deltas, in time proportional to the changes. Other pairs compare by
    /// a scan of the graphs. Every change is charged when it is made, deletions included,
    /// and blocks are read through the cache of `from`, which keeps none of them.
    ///
    /// Blank nodes keep their ids. New ones come from a range that no store of the family
    /// has used, without a change to the family's allocator. The store has no auxiliary
    /// indexes, guard or change log. `control` supplies cancellation and the deadline.
    #[doc(hidden)]
    pub fn overlay_change_with_parent(
        &self,
        (from, from_graphs): (&Arc<Snapshot>, &[Id]),
        (to, to_graphs): (&Arc<Snapshot>, &[Id]),
        mut options: StoreOptions,
        control: &WriteOptions,
        parent: Option<sparkles_budget::ParentHandle>,
    ) -> Result<(Store, Arc<Snapshot>)> {
        let control = controls(control);
        control.check()?;
        let owner = self.owner_dataset_id();
        if from.dataset_id != owner || to.dataset_id != owner {
            return Err(Error::invalid(
                "the compared states belong to a different dataset family",
            ));
        }
        if from.mask.is_some() || from.derived.is_some() {
            return Err(Error::invalid(
                "an overlay needs a complete state without a derived layer",
            ));
        }
        // A rebuilt generation would copy the shared index.
        options.bulk_threshold = u64::MAX;
        options.change_log = false;
        // The overlay reads the index through the cache of `from` and adds nothing to it.
        options.cache_bytes = 0;
        options.shared = None;
        let limit = options.max_memory_bytes;
        let live = &from.generation;
        let own = live
            .dvocab
            .fork_with_tail_bytes(from.dvocab_len, &[])
            .saturating_add(16 << 10);
        let mut memory = parent.map(sparkles_budget::LiveCredit::new);
        if let Some(memory) = &mut memory {
            memory
                .try_add(own)
                .map_err(crate::access::preparation::parent_error)?;
        }
        if let Some(limit) = limit.filter(|limit| own > *limit) {
            let h = crate::error::human_bytes;
            return Err(Error::StorageFull(format!(
                "the compared state would take about {}, over its limit of {}",
                h(own),
                h(limit)
            )));
        }
        let ordinal = u16::try_from(
            self.owned_set()?
                .next_ordinal()
                .max(self.branching.next_ordinal.load(Ordering::Relaxed)),
        )
        .map_err(|_| Error::invalid("no blank-node range remains for the compared state"))?;
        let dvocab = live
            .dvocab
            .fork_with_tail(from.dvocab_len, &[], || control.check())?;
        let root = CommitInfo {
            seq: from.commit,
            timestamp_ms: commit::now_ms(),
            kind: CommitKind::Create,
            inserted: 0,
            deleted: 0,
            quads: from.len(),
            generation: 0,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        };
        let mut store = Store::in_memory_from(
            options,
            Arc::new(Generation::memory_fork(live, dvocab, from.dvocab_len)),
            crate::branch::bnode_range_start(ordinal),
            BTreeMap::new(),
            root,
            uuid::Uuid::new_v4(),
            None,
        );
        let mut state = (*store.snapshot()).clone();
        state.delta = from.delta.clone();
        store.cache = Arc::new(from.cache.read_through());
        state.cache = store.cache.clone();
        let state = Arc::new(state);
        store.current.store(state.clone());
        store.overlay = Some(Allocated {
            shared: delta_bytes(&state.delta),
            own: AtomicU64::new(0),
            staged: AtomicU64::new(0),
        });
        store.shared_bytes = store
            .state_memory(&state.generation, &state.delta)
            .saturating_sub(own);
        store.private_memory = memory.map(Mutex::new);
        let next = ordinal as u64 + 1;
        store.owned_set()?.reserve_memory_ordinals(next)?;
        store.branching.next_ordinal.store(next, Ordering::Relaxed);

        let mut txn = store.write_with(CommitKind::Transaction, control.clone());
        if shares_ids(from, to) {
            apply_shared(&mut txn, (from, from_graphs), (to, to_graphs), &control)?;
        } else {
            apply_compared(&mut txn, (from, from_graphs), (to, to_graphs), &control)?;
        }
        control.check()?;
        txn.commit()?;
        Ok((store, state))
    }
}

/// Apply the changes between two states whose deltas compare as ids.
fn apply_shared(
    txn: &mut WriteTxn<'_>,
    (from, from_graphs): (&Snapshot, &[Id]),
    (to, to_graphs): (&Snapshot, &[Id]),
    control: &WriteOptions,
) -> Result<()> {
    let mut failed = None;
    let mut seen = 0u64;
    from.delta.changes_since(&to.delta, |quad| {
        let step = (|| {
            seen += 1;
            if seen.is_multiple_of(1024) {
                control.check()?;
            }
            if !from_graphs.contains(&quad[3]) && !to_graphs.contains(&quad[3]) {
                return Ok(());
            }
            // A quad can come once from each delta. Both changes below are idempotent.
            let added = to.contains(quad)?;
            if added == from.contains(quad)? {
                return Ok(());
            }
            if !added {
                txn.delete(*quad)?;
                return Ok(());
            }
            let mut ids = *quad;
            for id in &mut ids {
                // A term `from` does not reach has another id here, or none yet.
                if id.tag() == Tag::Delta && id.payload() >= from.dvocab_len {
                    let key = to
                        .key(*id)
                        .ok_or_else(|| Error::Corrupt("a compared state lost a term".into()))?;
                    *id = txn.intern_key(&key)?;
                }
            }
            txn.insert(ids)?;
            Ok(())
        })();
        failed = step.err();
        failed.is_none()
    });
    failed.map_or(Ok(()), Err)
}

/// Apply the changes between any two states, found by a scan of the graphs.
fn apply_compared(
    txn: &mut WriteTxn<'_>,
    (from, from_graphs): (&Snapshot, &[Id]),
    (to, to_graphs): (&Snapshot, &[Id]),
    control: &WriteOptions,
) -> Result<()> {
    let mut graphs: Vec<GraphName> = Vec::new();
    for (state, ids) in [(from, from_graphs), (to, to_graphs)] {
        for &id in ids {
            let name = preview::graph_name(state, id)
                .ok_or_else(|| Error::Corrupt("a compared state lost a graph name".into()))?;
            if !graphs.contains(&name) {
                graphs.push(name);
            }
        }
    }
    let store = txn.store;
    let staged = &store
        .overlay
        .as_ref()
        .ok_or_else(|| Error::invalid("a comparison is applied to an overlay alone"))?
        .staged;
    for graph in graphs {
        let options = diff::DiffOptions {
            graph: Some(graph),
            cancel: control.cancel.clone(),
            cancellation: control.cancellation.clone(),
            deadline: control.deadline,
            ..Default::default()
        };
        // The rows of one graph are live while they are applied, beside all that the
        // transaction holds, so both sides of the account are admitted as one sum.
        let changes = {
            let txn = &*txn;
            let admit = |bytes: u64| {
                staged.fetch_add(bytes, Ordering::Relaxed);
                store.check_memory(txn.memory_size())
            };
            diff::compare_change_keys(from, to, &options, Some(&admit))?
        };
        for (i, (key, added)) in changes.into_iter().enumerate() {
            if i.is_multiple_of(1024) {
                control.check()?;
            }
            match merge::quad_ids(txn, &key, added)? {
                Some(quad) if added => {
                    txn.insert(quad)?;
                }
                Some(quad) => {
                    txn.delete(quad)?;
                }
                None => {}
            }
        }
        staged.store(0, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(test)]
#[path = "overlay_tests.rs"]
mod tests;
