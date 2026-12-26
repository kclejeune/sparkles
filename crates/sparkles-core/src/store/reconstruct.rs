//! Past states rebuilt from the change log. A commit that no retained generation holds
//! stays readable while the change log records every commit between it and the next
//! retained state: the read starts from that later state and undoes the recorded
//! changes, newest first. The result is an ordinary delta over the later state's index,
//! with a private dictionary for the terms that state no longer has.

use super::branching::readonly::{OriginRead, Purpose};
use super::changelog::{BudgetGuard, LogFilter, MemoryBudget, Unrecorded, UnrecordedReason};
use super::diff::QuadKey;
use super::history_limited::{self, SnapshotCharge};
use super::*;
use crate::history::{At, LOG_GENERATION, Resolved};

/// Commits undone per scan of the change log. The log's lock is released between scans,
/// so a long reconstruction does not hold back the commits being recorded.
const COMMITS_PER_SCAN: u64 = 256;

/// An estimate of what a dictionary entry takes besides its key, which the entry's list
/// and map share.
const TERM_BYTES: u64 = 192;

/// What the change log makes of a commit that no generation holds.
pub(super) enum LogState {
    Read(Arc<Snapshot>, SnapshotCharge),
    Gone(Why),
}

/// Why the change log cannot bring a commit back.
pub(super) enum Why {
    /// the store has no change log, or the reader does not use it
    NoLog,
    /// commits after the requested one whose changes are not recorded
    Unrecorded(Unrecorded),
    /// a recorded change does not fit the state it was to be undone from
    Mismatch(u64),
}

impl Why {
    /// `error` with this reason in its message, when it is a `HistoryGone`.
    pub(super) fn explain(self, mut error: Error) -> Error {
        if let Error::HistoryGone(gone) = &mut error {
            match self {
                Why::NoLog => {}
                Why::Unrecorded(hole) => {
                    let commits = if hole.from == hole.to {
                        format!("commit {}", hole.to)
                    } else {
                        format!("commits {} to {}", hole.from, hole.to)
                    };
                    let reason = match hole.reason {
                        UnrecordedReason::BeforeLog => "older than the log",
                        UnrecordedReason::Bulk => "a bulk commit too large to record",
                        UnrecordedReason::Gap => "a gap in the log",
                    };
                    gone.message.push_str(&format!(
                        "; the change log does not record {commits} ({reason})"
                    ));
                }
                Why::Mismatch(seq) => gone.message.push_str(&format!(
                    "; the change log's record of commit {seq} does not match the retained state after it"
                )),
            }
        }
        error
    }
}

/// The state being taken back: a delta over a private generation.
struct Undo<'a> {
    generation: Arc<Generation>,
    cache: &'a BlockCache,
    delta: Delta,
    /// the estimated size of the private dictionary
    vocab_bytes: u64,
    /// The state's part of the budget that it shares with the records being decoded.
    held: BudgetGuard<'a>,
}

/// The state at a commit, taken back from a later one.
struct Undone {
    generation: Arc<Generation>,
    delta: Delta,
    vocab_bytes: u64,
    /// the size of the state for a history cache
    bytes: u64,
}

impl Undone {
    /// What a reader that keeps the state holds, beside what `from` holds.
    fn charge<C: HistoryRead>(&self, from: SnapshotCharge) -> SnapshotCharge {
        if !C::ACCOUNTS {
            return SnapshotCharge::default();
        }
        SnapshotCharge {
            delta_bytes: history_limited::preparation_delta_bytes(&self.delta)
                .max(history_limited::SHARED_SNAPSHOT_BYTES),
            generation_bytes: from.generation_bytes.saturating_add(self.vocab_bytes),
        }
    }
}

/// What undoing the change log came to.
enum Undoing {
    Done(Box<Undone>),
    Gone(Why),
}

/// The most that a reconstruction under `limit` may hold: what the read may still take,
/// and never more than a history cache of `capacity` bytes, which the state must fit.
fn ceiling<C: HistoryRead>(limit: &C, capacity: u64) -> u64 {
    if C::ACCOUNTS {
        limit.remaining().min(capacity)
    } else {
        capacity
    }
}

/// A budget of that ceiling. A capped read has `admit` ask its own controls as well, and
/// keeps the segment indexes it decodes to itself. Any other read leaves them in the
/// log's cache, so that the next batch of commits finds them.
fn budget<'a, C: HistoryRead>(
    ceiling: u64,
    admit: &'a dyn Fn(u64) -> Result<()>,
) -> MemoryBudget<'a> {
    let budget = MemoryBudget::new(ceiling);
    if C::ACCOUNTS {
        budget.admitted_by(Some(admit))
    } else {
        budget.sharing_indexes()
    }
}

/// Take `from` back to commit `seq` by undoing the changes that `log` records after it.
/// The decoded records and the growing state share one budget, and each is charged
/// before it is made.
fn undo_log<C: HistoryRead>(
    log: &ChangeLog,
    from: &Snapshot,
    seq: u64,
    limit: &C,
    capacity: u64,
    cache: &BlockCache,
) -> Result<Undoing> {
    // Only a delta can name delta terms, so a state without one needs none of them.
    let terms = if from.delta.is_empty() {
        0
    } else {
        from.dvocab_len
    };
    let vocab_bytes = if terms == 0 {
        0
    } else {
        from.generation.dvocab.with(|v| v.fork_bytes(terms))
    };
    let admit = |bytes: u64| limit.check(bytes);
    let budget = budget::<C>(ceiling(limit, capacity), &admit);
    // the private copies are admitted before they are made
    let mut held = budget.guard();
    held.resize(state_bytes::<C>(&from.delta).saturating_add(vocab_bytes))?;
    let mut undo = Undo {
        generation: Arc::new(Generation::memory_branch(&from.generation, terms)),
        cache,
        delta: from.delta.clone(),
        vocab_bytes,
        held,
    };
    // Each scan of a captured log walks it from its start and holds no lock, so all of
    // its commits are undone in one.
    let batch = match log.read_only_through() {
        Some(_) => u64::MAX,
        None => COMMITS_PER_SCAN,
    };
    let mut high = from.commit;
    while high > seq {
        let low = high.saturating_sub(batch - 1).max(seq + 1);
        let mut mismatch = None;
        let holes = log.scan(
            low,
            high,
            &LogFilter::default(),
            true,
            true,
            false,
            Some(&budget),
            &mut || limit.check(0),
            None,
            &mut |c, added, k| {
                if !undo.take_back(added, k, limit)? {
                    mismatch = Some(c.seq);
                    return Ok(false);
                }
                Ok(true)
            },
        )?;
        if let Some(at) = mismatch {
            tracing::warn!(
                target: "sparkles::store",
                commit = seq,
                record = at,
                "the change log does not match the retained state it is undone from"
            );
            return Ok(Undoing::Gone(Why::Mismatch(at)));
        }
        // retention dropped records since the caller looked at the log's coverage
        if let Some(hole) = holes.iter().max_by_key(|h| h.to) {
            return Ok(Undoing::Gone(Why::Unrecorded(*hole)));
        }
        high = low - 1;
    }
    undo.admit::<C>(0)?;
    limit.check(0)?;
    let bytes = delta_bytes(&undo.delta).saturating_add(undo.vocab_bytes);
    let Undo {
        generation,
        delta,
        vocab_bytes,
        ..
    } = undo;
    Ok(Undoing::Done(Box::new(Undone {
        generation,
        delta,
        vocab_bytes,
        bytes,
    })))
}

/// The bytes of a delta, as the read counts them: a capped read counts what the
/// allocations of its next change can take.
fn state_bytes<C: HistoryRead>(delta: &Delta) -> u64 {
    if C::ACCOUNTS {
        history_limited::preparation_mutation_bytes(delta)
    } else {
        delta_bytes(delta)
    }
}

impl Undo<'_> {
    /// The id of a recorded key. A term the later state lacks is added when `add`.
    fn id(&mut self, key: &[u8], add: bool) -> Result<Option<Id>> {
        match key.first() {
            None => return Ok(Some(Id::DEFAULT_GRAPH)),
            Some(b'_') => {
                let b: [u8; 8] = key
                    .get(1..9)
                    .and_then(|b| b.try_into().ok())
                    .ok_or_else(|| Error::Corrupt("a blank node key of the wrong length".into()))?;
                return Ok(Some(Id::new(crate::id::Tag::BNode, u64::from_be_bytes(b))));
            }
            Some(b'"') => {
                if let Some(id) = crate::id::inline_id(&crate::id::key_to_term(key)) {
                    return Ok(Some(id));
                }
            }
            Some(_) => {}
        }
        if let Some(id) = self.generation.base_id_for_write(key)? {
            return Ok(Some(id));
        }
        if let Some(n) = self.generation.dvocab.find(key) {
            return Ok(Some(Id::delta(n)));
        }
        if !add {
            return Ok(None);
        }
        let bytes = TERM_BYTES.saturating_add(key.len() as u64);
        self.held.grow(bytes)?;
        self.vocab_bytes = self.vocab_bytes.saturating_add(bytes);
        self.generation.intern_base_miss(key).map(Some)
    }

    /// Take back one recorded change. Returns whether the state had it: an added quad is
    /// present before its addition is undone, and a removed one absent.
    fn take_back<C: HistoryRead>(&mut self, added: bool, k: &QuadKey, limit: &C) -> Result<bool> {
        let mut q = [Id::UNDEF; 4];
        // the key is [g, s, p, o], ids are [s, p, o, g]
        for (i, slot) in [3usize, 0, 1, 2].into_iter().enumerate() {
            match self.id(&k[i], !added)? {
                Some(id) => q[slot] = id,
                None => return Ok(false),
            }
        }
        let spo = Perm::Spo.to_key(&q);
        let in_base = self.generation.perm(Perm::Spo).contains(self.cache, &spo)?;
        let present = if in_base {
            !self.delta.del[Perm::Spo.index()].contains(&spo)
        } else {
            self.delta.ins[Perm::Spo.index()].contains(&spo)
        };
        if present != added {
            return Ok(false);
        }
        self.admit::<C>(DELTA_QUAD_BYTES + 2 * DELTA_REIFIER_KEY_BYTES)?;
        apply_with(
            &self.generation,
            &mut self.delta,
            &q,
            !added,
            in_base,
            limit,
            self.vocab_bytes,
        )?;
        Ok(true)
    }

    /// Hold what the state takes now and `more`.
    fn admit<C: HistoryRead>(&mut self, more: u64) -> Result<()> {
        self.held.resize(
            state_bytes::<C>(&self.delta)
                .saturating_add(self.vocab_bytes)
                .saturating_add(more),
        )
    }
}

impl Store {
    /// The state at commit `r`, which no retained generation holds, from the change log.
    /// Call without the history lock.
    ///
    /// Concurrent readers of one commit may each rebuild it: the reconstruction has no
    /// flight. A persistent store keeps the state in its history cache, and an in-memory
    /// store, which has no such cache, rebuilds it for each read.
    pub(super) fn state_from_log<C: HistoryRead>(
        &self,
        seq: u64,
        r: &Resolved,
        limit: C,
        live: &Arc<Snapshot>,
    ) -> Result<LogState> {
        let read = limit.read_limit();
        let Some(log) = self
            .changelog
            .as_ref()
            .filter(|log| log.is_enabled() && read.options.reconstructs_from_log())
        else {
            return Ok(LogState::Gone(Why::NoLog));
        };
        if read.options.no_wait() {
            return Err(Error::invalid(
                "controlled view preparation would wait (no_wait)",
            ));
        }
        let capacity = self.history_cache_capacity();
        let admit = |bytes: u64| limit.check(bytes);
        let lookup = budget::<C>(ceiling(&limit, capacity), &admit);
        log.flush_with(false, &limit, Some(&lookup))?;
        limit.check(0)?;
        let next = self
            .retained_ranges(live.commit, &limit)?
            .into_iter()
            .map(|(from, _)| from)
            .find(|&from| from > seq)
            .unwrap_or(live.commit);
        let holes = log.unrecorded_in_with(seq + 1, next, &limit, Some(&lookup))?;
        if let Some(hole) = holes.last() {
            return Ok(LogState::Gone(Why::Unrecorded(*hole)));
        }
        if let Some(hist) = &self.history {
            let mut h = limit.read_limit().lock(hist)?;
            if let Some(i) = h
                .cache
                .iter()
                .position(|c| c.generation == LOG_GENERATION && c.seq == seq)
            {
                let generation_bytes = if C::ACCOUNTS {
                    h.cache[i].snap.generation.retained_bytes_with(&limit)?
                } else {
                    0
                };
                limit.check(
                    generation_bytes.saturating_add(history_limited::SHARED_SNAPSHOT_BYTES),
                )?;
                let mut cached = h.cache.remove(i);
                cached.snap.refresh_historical_indexes(live);
                let snap = cached.snap.clone();
                h.cache.insert(0, cached);
                h.hits += 1;
                return Ok(LogState::Read(
                    snap,
                    SnapshotCharge {
                        delta_bytes: history_limited::SHARED_SNAPSHOT_BYTES,
                        generation_bytes,
                    },
                ));
            }
            h.misses += 1;
        }

        // A generation collected since then leaves this read its own reconstruction from
        // the state after it, so the recursion only moves toward the head.
        let at = At::Commit(next);
        let later = self.resolve_in_seq(&at, r.head.max(live.commit), &limit)?;
        let (from, _, held) = self.materialize_snapshot(&at, limit, later, live)?;
        self.failpoint("history-reconstruct");
        let limit = limit.holding(held.total())?;
        let t0 = std::time::Instant::now();
        let undone = match undo_log(log, &from, seq, &limit, capacity, &self.cache)? {
            Undoing::Done(undone) => *undone,
            Undoing::Gone(why) => return Ok(LogState::Gone(why)),
        };
        let charge = undone.charge::<C>(held);
        let Undone {
            generation,
            delta,
            bytes,
            ..
        } = undone;
        let len = generation.dvocab.len_with(&limit)?;
        let snap = SnapshotBuilder::of_generation_with_len(self.shared(), generation, seq, len)
            .delta(delta)
            .index_failures(live.index_failures.clone())
            .geo(live.historical_geo())
            .historical(true)
            .build();
        let Some(hist) = &self.history else {
            return Ok(LogState::Read(Arc::new(snap), charge));
        };
        let mut h = limit.read_limit().lock(hist)?;
        h.materializations += 1;
        h.materialize_nanos += t0.elapsed().as_nanos() as u64;
        // A log-built state has no place in a write-ahead log to resume from.
        let end = wal::WalPoint { seq, offset: 0 };
        let snap = if C::ACCOUNTS {
            Self::cache_limited_snapshot(
                &mut h,
                snap,
                LOG_GENERATION,
                seq,
                bytes,
                end,
                &limit.read_limit(),
            )?
        } else {
            let current = commit::generation_number(&live.generation.name);
            Self::cache_snapshot(
                &mut h,
                snap,
                LOG_GENERATION,
                seq,
                bytes,
                end,
                current,
                r.head,
            )
        };
        Ok(LogState::Read(snap, charge))
    }

    /// The commits whose states this store keeps, as ascending disjoint ranges. The ranges
    /// are gathered and sorted under `control`.
    fn retained_ranges<C: crate::budgeted::Control>(
        &self,
        head: u64,
        control: &C,
    ) -> Result<Vec<(u64, u64)>> {
        if let Some(hist) = &self.history {
            let current = commit::generation_number(&self.snapshot().generation.name);
            return control
                .lock(hist)?
                .reconstructable_with(current, head, control);
        }
        match &self.mem_history {
            Some(mem) => control.lock(mem)?.reconstructable_with(head, control),
            None => Ok(vec![(head, head)]),
        }
    }

    /// The state of the cold branch `id` that `error` says no generation retains, from
    /// the branch's own change log and its next retained state. The branch is read
    /// without opening its store, and the state is not cached. Any other error, and one
    /// that the log cannot help with, is returned.
    pub(super) fn cold_state_from_log(
        &self,
        id: uuid::Uuid,
        at: &At,
        error: Error,
        limit: &crate::history::ReadLimit<'_>,
    ) -> Result<OriginRead> {
        let Error::HistoryGone(gone) = &error else {
            return Err(error);
        };
        let Some(metadata) = gone.metadata else {
            return Err(error);
        };
        let (seq, head) = (metadata.seq, gone.head);
        let Some(next) = gone
            .reconstructable
            .iter()
            .map(|range| range.0)
            .find(|&from| from > seq)
        else {
            return Err(error);
        };
        if limit.options.no_wait() {
            return Err(error);
        }
        let later =
            self.readonly_branch_read_limited(id, &At::Commit(next), Purpose::Snapshot, limit);
        let (from, held) = match later {
            Ok(OriginRead::View(from, _, held)) => (from, held),
            // opened meanwhile, so the caller reads the open store
            Ok(OriginRead::Resident(store)) => return Ok(OriginRead::Resident(store)),
            // collected meanwhile
            Ok(_) | Err(Error::HistoryGone(_)) => return Err(error),
            Err(other) => return Err(other),
        };
        let limit = limit.holding(held.total())?;
        let Some(log) = from.change_log.as_ref().filter(|log| log.is_enabled()) else {
            return Err(error);
        };
        let capacity = self.history_cache_capacity();
        let admit = |bytes: u64| limit.check(bytes);
        let lookup = MemoryBudget::new(ceiling(&limit, capacity)).admitted_by(Some(&admit));
        let holes = log.unrecorded_in_with(seq + 1, next, &limit, Some(&lookup))?;
        if let Some(hole) = holes.last() {
            return Err(Why::Unrecorded(*hole).explain(error));
        }
        let undone = match undo_log(log, &from, seq, &limit, capacity, &self.cache)? {
            Undoing::Done(undone) => *undone,
            Undoing::Gone(why) => return Err(why.explain(error)),
        };
        let charge = undone.charge::<crate::history::ReadLimit<'_>>(held);
        let len = undone.generation.dvocab.len_with(&limit)?;
        let shared = Shared {
            dataset_id: from.dataset_id,
            branch_id: from.branch_id,
            cache: &from.cache,
            results: &from.results,
            union_default_graph: from.union_default_graph,
            aggregate_errors: from.aggregate_errors,
            geo_op_vertices: from.geo_op_vertices,
            change_log: from.change_log.clone(),
            managed: from.managed.clone(),
            history_origin: from.history_origin.clone(),
        };
        let snapshot = SnapshotBuilder::of_generation_with_len(shared, undone.generation, seq, len)
            .delta(undone.delta)
            .index_failures(from.index_failures.clone())
            .geo(from.geo.clone())
            .historical(true)
            .build();
        Ok(OriginRead::View(
            Arc::new(snapshot),
            Resolved {
                at: at.clone(),
                commit: metadata,
                head,
                historical: true,
            },
            charge,
        ))
    }

    /// The commits that no retained state holds and that a read can reconstruct from the
    /// change log, as ascending disjoint inclusive ranges. They are disjoint from
    /// [`HistoryStatus::reconstructable`](crate::history::HistoryStatus::reconstructable).
    /// The call reads the log's index of every segment between the retained states, not
    /// its records.
    pub fn reconstructable_from_log(&self) -> Result<Vec<(u64, u64)>> {
        let Some(log) = self.changelog.as_ref().filter(|log| log.is_enabled()) else {
            return Ok(Vec::new());
        };
        log.flush(false)?;
        let head = self.snapshot().commit;
        // The catalog must still identify the commit, and a branch reads the commit it
        // starts from, and those before it, on its upstream.
        let Some(mut next) = self.catalog.lock().first().map(|c| c.seq) else {
            return Ok(Vec::new());
        };
        if let Some(ident) = &self.branching.ident {
            next = next.max(ident.from.seq + 1);
        }
        let mut ranges = Vec::new();
        for (from, to) in self.retained_ranges(head, &crate::budgeted::Unlimited)? {
            if next < from {
                let holes = log.unrecorded_in(next + 1, from)?;
                let start = holes.iter().map(|h| h.to).fold(next, u64::max);
                if start < from {
                    ranges.push((start, from - 1));
                }
            }
            next = next.max(to.saturating_add(1));
        }
        Ok(ranges)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{HistoryOptions, ReadControl, ReadLimit};
    use std::cell::Cell;

    /// Cancels the read at its check number `at`.
    struct CancelAt {
        checks: Cell<usize>,
        at: usize,
    }

    impl ReadControl for CancelAt {
        fn check_read(&self) -> Result<()> {
            self.checks.set(self.checks.get() + 1);
            if self.checks.get() >= self.at {
                return Err(Error::Cancelled);
            }
            Ok(())
        }

        fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
            HistoryOptions::default().temporary(memory_bytes)
        }
    }

    #[test]
    fn the_retained_ranges_are_gathered_under_the_reads_control() {
        let dir = tempfile::tempdir().unwrap();
        for s in [
            Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap(),
            Store::in_memory(StoreOptions::default()),
        ] {
            for i in 0..3 {
                crate::sparql::update::update(
                    &s,
                    &format!("INSERT DATA {{ <urn:s{i}> <urn:p> {i} }}"),
                    &Default::default(),
                )
                .unwrap();
            }
            let head = s.snapshot().commit;
            let options = HistoryOptions::default();
            let within = |options: &dyn ReadControl, memory: u64| {
                s.retained_ranges(
                    head,
                    &ReadLimit {
                        options,
                        memory: Some(memory),
                        held: 0,
                    },
                )
            };
            assert_eq!(
                within(&options, 1 << 20).unwrap(),
                s.retained_ranges(head, &crate::budgeted::Unlimited)
                    .unwrap()
            );
            // the ranges are charged to the read
            assert!(matches!(
                within(&options, 512),
                Err(Error::BudgetExceeded(_))
            ));
            // the lock is taken in two checks, so the third is made with the lock held
            let cancel = CancelAt {
                checks: Cell::new(0),
                at: 3,
            };
            assert!(matches!(within(&cancel, 1 << 20), Err(Error::Cancelled)));
        }
    }
}
