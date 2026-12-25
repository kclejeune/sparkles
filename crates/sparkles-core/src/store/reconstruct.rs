//! Past states rebuilt from the change log. A commit that no retained generation holds
//! stays readable while the change log records every commit between it and the next
//! retained state: the read starts from that later state and undoes the recorded
//! changes, newest first. The result is an ordinary delta over the later state's index,
//! with a private dictionary for the terms that state no longer has.

use super::changelog::{LogFilter, MemoryBudget, Unrecorded, UnrecordedReason};
use super::diff::QuadKey;
use super::history_limited::{self, SnapshotCharge};
use super::*;
use crate::history::{At, LOG_GENERATION, Resolved};

/// Commits undone per scan of the change log. The log's lock is released between scans,
/// so a long reconstruction does not hold back the commits being recorded.
const COMMITS_PER_SCAN: u64 = 256;

/// Changes undone between two checks of the state's size.
const CHANGES_PER_CHECK: u64 = 64;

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
    generation: &'a Generation,
    cache: &'a BlockCache,
    delta: Delta,
    /// the estimated size of the private dictionary
    vocab_bytes: u64,
    changes: u64,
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
        self.vocab_bytes = self
            .vocab_bytes
            .saturating_add(TERM_BYTES.saturating_add(key.len() as u64));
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
        apply_with(
            self.generation,
            &mut self.delta,
            &q,
            !added,
            in_base,
            limit,
            self.vocab_bytes,
        )?;
        self.changes += 1;
        Ok(true)
    }

    fn bytes(&self) -> u64 {
        delta_bytes(&self.delta).saturating_add(self.vocab_bytes)
    }

    fn check<C: HistoryRead>(&self, limit: &C, capacity: u64) -> Result<()> {
        limit.check(if C::ACCOUNTS {
            history_limited::preparation_mutation_bytes(&self.delta)
                .saturating_add(self.vocab_bytes)
        } else {
            0
        })?;
        if self.bytes() > capacity {
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit: capacity,
                requested: self.bytes(),
            }));
        }
        Ok(())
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
        log.flush(false)?;
        limit.check(0)?;
        let next = self
            .retained_ranges(live.commit)
            .into_iter()
            .map(|(from, _)| from)
            .find(|&from| from > seq)
            .unwrap_or(live.commit);
        let holes = log.unrecorded_in_checked(seq + 1, next, &mut || limit.check(0))?;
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
        limit.check(vocab_bytes)?;
        let generation = Arc::new(Generation::memory_branch(&from.generation, terms));
        let capacity = self.history_cache_capacity();
        let mut undo = Undo {
            generation: &generation,
            cache: &self.cache,
            delta: from.delta.clone(),
            vocab_bytes,
            changes: 0,
        };
        undo.check(&limit, capacity)?;
        let mut high = next;
        while high > seq {
            let low = high.saturating_sub(COMMITS_PER_SCAN - 1).max(seq + 1);
            // A capped read bounds the records it decodes by what it may still hold.
            let budget = C::ACCOUNTS.then(|| {
                MemoryBudget::new(
                    limit.remaining().saturating_sub(
                        history_limited::preparation_mutation_bytes(&undo.delta)
                            .saturating_add(undo.vocab_bytes),
                    ),
                )
            });
            let mut mismatch = None;
            let holes = log.scan(
                low,
                high,
                &LogFilter::default(),
                true,
                true,
                false,
                budget.as_ref(),
                &mut || limit.check(0),
                None,
                &mut |c, added, k| {
                    if !undo.take_back(added, k, &limit)? {
                        mismatch = Some(c.seq);
                        return Ok(false);
                    }
                    if undo.changes.is_multiple_of(CHANGES_PER_CHECK) {
                        undo.check(&limit, capacity)?;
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
                return Ok(LogState::Gone(Why::Mismatch(at)));
            }
            // retention dropped records since the check above
            if let Some(hole) = holes.iter().max_by_key(|h| h.to) {
                return Ok(LogState::Gone(Why::Unrecorded(*hole)));
            }
            high = low - 1;
        }
        undo.check(&limit, capacity)?;
        let bytes = undo.bytes();
        let Undo {
            delta, vocab_bytes, ..
        } = undo;
        let charge = SnapshotCharge {
            delta_bytes: if C::ACCOUNTS {
                history_limited::preparation_delta_bytes(&delta)
                    .max(history_limited::SHARED_SNAPSHOT_BYTES)
            } else {
                0
            },
            generation_bytes: if C::ACCOUNTS {
                held.generation_bytes.saturating_add(vocab_bytes)
            } else {
                0
            },
        };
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

    /// The commits whose states this store keeps, as ascending disjoint ranges.
    fn retained_ranges(&self, head: u64) -> Vec<(u64, u64)> {
        if let Some(hist) = &self.history {
            let current = commit::generation_number(&self.snapshot().generation.name);
            return hist.lock().reconstructable(current, head);
        }
        match &self.mem_history {
            Some(mem) => mem.lock().reconstructable(head),
            None => vec![(head, head)],
        }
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
        for (from, to) in self.retained_ranges(head) {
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
