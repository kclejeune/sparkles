//! C08 named inputs. Never consult a dataset change log for superseded history.
//! The only fallback is two bounded, published states of consecutive commits.

use super::{ChangeLog, LogFilter, MemoryBudget, Unrecorded};
use crate::error::{Error, Result};
use crate::history::{At, ReadControl, ReadLimit};
use crate::id::{self, Id, Tag};
use crate::index::{ALL_COLS, Key, Perm, pad};
use crate::store::{Chunk, Snapshot, Store};
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, atomic::Ordering};

const WINDOW: u64 = 1024;
const BYTES: u64 = 16 << 20;

// Only a gap read needs to lend the stop to cold metadata preparations.
struct Stop<'a> {
    poll: &'a dyn Fn() -> Result<()>,
    prepare: Option<&'a dyn Fn(u64) -> Result<crate::access::Preparation>>,
}

impl ReadControl for Stop<'_> {
    fn check_read(&self) -> Result<()> {
        (self.poll)()
    }

    // Drop cannot return an interruption. Leave a contended completion for
    // the next reader or collector, as a no-wait preparation does.
    fn no_wait_on_settle(&self) -> bool {
        true
    }

    fn require_retained_prefix(&self) -> bool {
        true
    }

    fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
        let prepare = self.prepare.ok_or_else(|| {
            Error::HistoryUnsupported("freshness preparation outside a gap read".into())
        })?;
        prepare(memory_bytes)
    }
}

// Register the borrowed poll only for a missing commit. Keep the outer
// error latch and all bytes already held by the input window.
fn with_gap_control<R>(limit: ReadLimit<'_>, read: impl FnOnce(ReadLimit<'_>) -> R) -> R {
    let poll = || limit.options.check_read();
    #[cfg(test)]
    let borrowed = || {
        tests::PROOF_POLLS.with(|count| count.set(count.get() + 1));
        poll()
    };
    #[cfg(not(test))]
    let borrowed = poll;
    crate::access::Preparation::with_borrowed_stop(&borrowed, |prepare| {
        let stop = Stop {
            poll: &poll,
            prepare: Some(prepare),
        };
        read(ReadLimit {
            options: &stop,
            ..limit
        })
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Lineage {
    epoch: u64,
    floor: u32,
    dataset: uuid::Uuid,
}

fn lineage(store: &Store, limit: ReadLimit<'_>) -> Result<Option<Lineage>> {
    let rep = limit.lock(&store.replication)?;
    Ok(
        (!rep.same_head_in_progress && !rep.history_poisoned).then(|| Lineage {
            epoch: rep.history_epoch,
            floor: rep.file.min_history_generation.unwrap_or(0),
            dataset: store.dataset_id(),
        }),
    )
}

#[derive(Hash, PartialEq, Eq)]
struct MemoKey {
    dataset: uuid::Uuid,
    generation: u64,
    commit: u64,
    named: Vec<String>,
}

#[derive(Clone, Copy)]
struct Proof {
    lineage: Lineage,
    drops: u64,
    through: u64,
    changed: bool,
}

static MEMO: OnceLock<Mutex<HashMap<MemoKey, Proof>>> = OnceLock::new();

impl Store {
    /// Check watched IRIs and the optional default graph in `(after, at]`.
    /// None denotes insufficient history. Only the caller's stop error escapes.
    /// The stop poll can run under store locks. It must not block or re-enter the store.
    #[doc(hidden)]
    pub fn reasoning_inputs_changed(
        &self,
        dataset: uuid::Uuid,
        after: u64,
        at: u64,
        watched: Vec<String>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Option<bool>> {
        self.reasoning_inputs_changed_at(dataset, after, at, None, watched, check)
    }

    /// Like [`Self::reasoning_inputs_changed`], optionally for a retained view.
    /// The stop poll can run under store locks. It must not block or re-enter the store.
    #[doc(hidden)]
    pub fn reasoning_inputs_changed_at(
        &self,
        dataset: uuid::Uuid,
        after: u64,
        at: u64,
        pinned: Option<&Snapshot>,
        watched: Vec<String>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Option<bool>> {
        // A session stop can carry a component-specific budget error and need
        // not repeat. Keep its first error separate from unavailable history.
        let stopped = RefCell::new(None);
        let poll = || {
            if stopped.borrow().is_some() {
                return Err(Error::Cancelled);
            }
            check().map_err(|error| {
                stopped.replace(Some(error));
                Error::Cancelled
            })
        };
        let stop = Stop {
            poll: &poll,
            prepare: None,
        };
        let limit = ReadLimit {
            options: &stop,
            memory: Some(BYTES),
            held: 0,
        };
        let result = self.check_named_inputs(dataset, after, at, pinned, watched, limit);
        if let Some(error) = stopped.into_inner() {
            return Err(error);
        }
        check()?;
        Ok(result.ok().flatten())
    }

    fn check_named_inputs(
        &self,
        dataset: uuid::Uuid,
        after: u64,
        at: u64,
        pinned: Option<&Snapshot>,
        mut named: Vec<String>,
        limit: ReadLimit<'_>,
    ) -> Result<Option<bool>> {
        let Some(origin) = lineage(self, limit)? else {
            return Ok(None);
        };
        let live = self.snapshot();
        if dataset != origin.dataset || at > live.commit || after > at {
            return Ok(None);
        }
        // A request can have pinned its view before this epoch began. A
        // compaction changes the live UID too, but unlike replacement it
        // does not invalidate earlier generations in this open family.
        if pinned.is_some_and(|snap| {
            snap.commit != at
                || !self.holds_state(snap)
                || crate::commit::generation_number(&snap.generation.name) < origin.floor
        }) {
            return Ok(None);
        }
        if after == at {
            return Ok((lineage(self, limit)? == Some(origin)).then_some(false));
        }
        // A mixed record must read the catalog and named graphs within
        // one lineage. The memo only ever answers for the named inputs.
        let watches_default = named.iter().any(|name| name == "default");
        named.retain(|name| name != "default");
        let default_changed = watches_default
            && limit
                .lock(&self.catalog)?
                .default_graph_changed_with(after, at, &limit)?;
        if default_changed || named.is_empty() {
            return Ok((lineage(self, limit)? == Some(origin)).then_some(default_changed));
        }
        let key = MemoKey {
            dataset,
            generation: live.generation.uid,
            commit: after,
            named,
        };
        drop(live);
        // The durable generation floor survives reopen and subsequent writes.
        // The old dataset log has no provenance cut, even for a matching UUID.
        let log = self
            .change_log()
            .filter(|log| {
                origin.floor == 0 && log.read_only_through().is_none() && log.is_enabled()
            })
            .map(Arc::as_ref);
        let stamp = || log.filter(|l| l.is_enabled()).map(ChangeLog::drops);
        let drops = stamp();
        let cache = drops.filter(|_| {
            key.named.capacity() <= 128
                && key.named.iter().map(String::capacity).sum::<usize>() <= 4096
        });
        let mut start = after;
        if let Some(count) = cache {
            let prior = limit
                .lock(MEMO.get_or_init(Default::default))?
                .get(&key)
                .copied();
            if let Some(p) = prior.filter(|p| p.lineage == origin && p.drops == count) {
                if at <= p.through || p.changed {
                    if stamp() == drops {
                        return Ok((lineage(self, limit)? == Some(origin))
                            .then_some(p.changed && at >= p.through));
                    }
                } else {
                    start = p.through;
                }
            }
        }
        let mut scan = self.scan_inputs(log, &key.named, start, at, limit)?;
        // A concurrent trim or reset can remove a reused prefix. Retry once
        // from the materialization, without publishing under an obsolete stamp.
        if drops.is_some() && stamp() != drops {
            scan = self.scan_inputs(log, &key.named, after, at, limit)?;
        }
        if lineage(self, limit)? != Some(origin) {
            return Ok(None);
        }
        if let Some(count) = cache
            && let Some(through) = scan.log_through
            && stamp() == drops
            && self.snapshot().generation.uid == key.generation
        {
            let mut memo = limit.lock(MEMO.get_or_init(Default::default))?;
            if memo.len() >= 1024 && !memo.contains_key(&key) {
                memo.clear();
            }
            if memo
                .get(&key)
                .is_none_or(|p| p.lineage != origin || p.drops != count || p.through < through)
            {
                memo.insert(
                    key,
                    Proof {
                        lineage: origin,
                        drops: count,
                        through,
                        changed: scan.answer == Some(true),
                    },
                );
            }
        }
        Ok(scan.answer)
    }
}

struct Scan {
    answer: Option<bool>,
    // Only an uninterrupted log prefix proves earlier positions too.
    log_through: Option<u64>,
}

impl Store {
    fn scan_inputs(
        &self,
        log: Option<&ChangeLog>,
        names: &[String],
        mut start: u64,
        at: u64,
        limit: ReadLimit<'_>,
    ) -> Result<Scan> {
        let mut complete = true;
        let mut log_only = true;
        while start < at {
            limit.check(0)?;
            let mut end = at.min(start.saturating_add(WINDOW));
            let mut page = None;
            if let Some(log) = log.filter(|l| l.is_enabled()) {
                loop {
                    let read = log.input_window(names, start + 1, end, limit);
                    limit.check(0)?;
                    match read {
                        Ok(result) => {
                            page = Some(result);
                            break;
                        }
                        Err(_) if end > start + 1 && log.is_enabled() => {
                            end = start + (end - start) / 2
                        }
                        Err(_) => break,
                    }
                }
            }
            let (witness, holes) = match page {
                Some(pair) => pair,
                None => (
                    None,
                    vec![Unrecorded {
                        from: start + 1,
                        to: end,
                        reason: super::UnrecordedReason::Gap,
                    }],
                ),
            };
            // A known change answers this target even if the first change is
            // unknowable. Never certify earlier targets across such a gap.
            if let Some(seq) = witness {
                return Ok(Scan {
                    answer: Some(true),
                    log_through: (log_only && holes.iter().all(|h| h.from > seq)).then_some(seq),
                });
            }
            let held = (holes.capacity() * size_of::<Unrecorded>()) as u64;
            for gap in holes {
                log_only = false;
                for seq in gap.from..=gap.to {
                    let delta = with_gap_control(limit.holding(held)?, |bounded| {
                        self.compare_inputs(names, seq, bounded)
                    });
                    limit.check(0)?;
                    match delta {
                        Ok(true) => {
                            return Ok(Scan {
                                answer: Some(true),
                                log_through: None,
                            });
                        }
                        Ok(false) => {}
                        Err(_) => complete = false,
                    }
                }
            }
            start = end;
        }
        Ok(Scan {
            answer: complete.then_some(false),
            log_through: log_only.then_some(at),
        })
    }
}

impl ChangeLog {
    fn input_window(
        &self,
        names: &[String],
        first: u64,
        last: u64,
        limit: ReadLimit<'_>,
    ) -> Result<(Option<u64>, Vec<Unrecorded>)> {
        let budget = MemoryBudget::new(limit.remaining());
        // Include graph keys, their hashes and the filter vector before allocation.
        for name in names {
            limit.check(0)?;
            budget.charge((name.len() as u64).saturating_add(128))?;
        }
        let mut keys = Vec::with_capacity(names.len());
        for name in names {
            limit.check(0)?;
            keys.push(id::iri_key(name));
        }
        let filter = LogFilter {
            keys: [Some(keys), None, None, None],
        };
        loop {
            // Leave queued transactions to the existing writer. Flushing them
            // here would allocate and encode an unbounded backlog on this read.
            {
                let inner = limit.lock(&self.inner)?;
                if !self.is_enabled() {
                    return Err(Error::WriterBusy);
                }
                if inner.last.unwrap_or(0) < last
                    && self.scheduled.load(Ordering::Acquire)
                    && limit
                        .lock(&self.pending)?
                        .front()
                        .is_some_and(|p| p.commit.seq <= last)
                {
                    drop(inner);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
            }
            let mut witness = None;
            let result = self.scan(
                first,
                last,
                &filter,
                false,
                false,
                true,
                Some(&budget),
                &mut || limit.check(0),
                None,
                &mut |commit, _, _| {
                    witness = Some(commit.seq);
                    Ok(false)
                },
            );
            match result {
                Err(Error::WriterBusy) => continue,
                result => return result.map(|holes| (witness, holes)),
            }
        }
    }
}

impl Store {
    fn compare_inputs(&self, names: &[String], seq: u64, limit: ReadLimit<'_>) -> Result<bool> {
        let read = |at, limit: ReadLimit<'_>| {
            self.snapshot_at_inner_mode(
                &At::Commit(at),
                limit.options,
                Some(limit.remaining()),
                true,
            )
        };
        let (a, _, a_charge) = read(seq - 1, limit)?;
        let limit = limit.holding(a_charge.total())?;
        let (b, _, b_charge) = read(seq, limit)?;
        let limit = limit.holding(b_charge.total())?;
        for name in names {
            if different(&a, &b, name, limit)? || different(&b, &a, name, limit)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

// Stream one graph range and probe the other state, including across bulk
// generations whose dictionaries assign different IDs to the same term.
fn different(from: &Snapshot, to: &Snapshot, name: &str, limit: ReadLimit<'_>) -> Result<bool> {
    let Some(graph) =
        from.lookup_iri_controlled(name, &mut |n| limit.check(n as u64), &mut || limit.check(0))?
    else {
        return Ok(false);
    };
    let p = Perm::Gspo;
    let prefix = [graph.0];
    let same = Arc::ptr_eq(&from.generation, &to.generation);
    let mut changed = false;
    // Leave room for a membership probe and vocabulary scratch while a
    // source block is pinned.
    let side = ReadLimit {
        memory: Some(limit.held + limit.remaining() / 2),
        ..limit
    };
    from.scan_between_cols_with(
        p,
        pad(&prefix, 0),
        pad(&prefix, u64::MAX),
        ALL_COLS,
        &side,
        |chunk| {
            let mut visit = |key: Key| -> Result<bool> {
                side.check(0)?;
                let mut quad = p.to_quad(&key);
                if !same {
                    for id in &mut quad {
                        let Some(mapped) = translate(from, to, *id, side)? else {
                            changed = true;
                            return Ok(false);
                        };
                        *id = mapped;
                    }
                }
                let k = Perm::Spo.to_key(&quad);
                let pi = Perm::Spo.index();
                changed = !to.delta.ins[pi].contains(&k)
                    && (to.delta.del[pi].contains(&k)
                        || !to.perm(Perm::Spo).contains_with(&to.cache, &k, &side, 0)?);
                Ok(!changed)
            };
            match chunk {
                Chunk::Row(key) => visit(key),
                Chunk::Block(block, start, end) => {
                    for i in start..end {
                        if !visit(block.key(i))? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
            }
        },
    )?;
    Ok(changed)
}

fn translate(from: &Snapshot, to: &Snapshot, id: Id, limit: ReadLimit<'_>) -> Result<Option<Id>> {
    let key = match id.tag() {
        Tag::Vocab => from.generation.vocab.get_owned_with_controlled(
            from.generation.vocab.rank_or_end(id).0,
            |old, new| limit.check((old as u64).saturating_add(new as u64)),
            |n| limit.check(n as u64),
            |_| limit.check(0),
            Ok,
        )?,
        Tag::Delta if id.payload() < from.dvocab_len => {
            from.generation.dvocab.with_control(&limit, 0, |v| {
                let Some(key) = v.get(id.payload()) else {
                    return Ok(None);
                };
                limit.check(key.len() as u64)?;
                Ok(Some(key.to_vec()))
            })?
        }
        Tag::Delta => None,
        _ => return Ok(Some(id)),
    }
    .ok_or_else(|| Error::Corrupt("missing history vocabulary key".into()))?;
    to.find_key_controlled(&key, || limit.check(key.capacity() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreOptions;
    use std::time::{Duration, Instant};

    fn update(store: &Store, body: &str) {
        crate::sparql::update::update(store, body, &Default::default()).unwrap();
    }

    thread_local! {
        pub(super) static PROOF_POLLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    fn summarized_parent() -> (tempfile::TempDir, Store, u32, u64) {
        sealed_parent("urn:other", false, true)
    }

    fn add_bulk(store: &Store, graph: &str) {
        use crate::io::{RdfFormat, Source};
        let body: String = (0..40)
            .map(|i| format!("<urn:x{i}> <urn:p> \"{i}\" <{graph}> .\n"))
            .collect();
        store
            .load(&[Source::from_bytes(
                body.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        assert!(store.head_commit().bulk);
    }

    // Only a later fenced transaction in the same WAL can replace the missing
    // annotation as a durability witness. A bulk child starts another generation.
    fn sealed_parent(
        graph: &str,
        fenced: bool,
        change_log: bool,
    ) -> (tempfile::TempDir, Store, u32, u64) {
        use crate::history::Retention;
        use crate::store::{HistoryQuery, UnrecordedReason};

        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions {
            bulk_threshold: 10,
            change_log_bulk_max_quads: 1,
            change_log,
            history_max_generations: 4,
            ..Default::default()
        };
        let store = Store::open(dir.path(), opts.clone()).unwrap();
        store
            .set_retention(Retention {
                keep_commits: Some(10),
                ..Default::default()
            })
            .unwrap();
        update(
            &store,
            "INSERT DATA { GRAPH <urn:onto> { <urn:s> a <urn:T> } }",
        );
        update(
            &store,
            "INSERT DATA { GRAPH <urn:other> { <urn:a> a <urn:T> . <urn:c> a <urn:T> } }",
        );
        let mut query = crate::sparql::QueryOptions::default();
        query.write.message = Some(Arc::from("annotated parent"));
        crate::sparql::update::update(
            &store,
            "INSERT DATA { GRAPH <urn:other> { <urn:b> a <urn:T> } }",
            &query,
        )
        .unwrap();
        if fenced {
            update(
                &store,
                "INSERT DATA { GRAPH <urn:other> { <urn:fence> a <urn:T> } }",
            );
        }
        assert!(!store.head_commit().bulk);
        let n = store.snapshot().commit;
        let owner = crate::commit::generation_number(&store.snapshot().generation.name);
        add_bulk(&store, graph);
        assert_eq!(store.snapshot().commit, n + 1);
        if change_log {
            store.flush_change_log().unwrap();
        }
        drop(store);
        let store = Store::open(dir.path(), opts).unwrap();
        if change_log {
            let page = store.history_changes(&HistoryQuery::default()).unwrap();
            assert!(page.unrecorded.iter().any(|hole| {
                hole.reason == UnrecordedReason::Bulk && hole.from <= n + 1 && n < hole.to
            }));
        }
        (dir, store, owner, n)
    }

    fn bulk_answer(store: &Store, n: u64) -> Option<bool> {
        store
            .reasoning_inputs_changed(
                store.dataset_id(),
                n,
                n + 1,
                vec!["urn:onto".into()],
                &|| Ok(()),
            )
            .unwrap()
    }

    fn gap_answer(store: &Store, seq: u64) -> Option<bool> {
        let stop = Stop {
            poll: &|| Ok(()),
            prepare: None,
        };
        let limit = ReadLimit {
            options: &stop,
            memory: Some(BYTES),
            held: 0,
        };
        store
            .scan_inputs(None, &["urn:onto".into()], seq - 1, seq, limit)
            .unwrap()
            .answer
    }

    fn remove_annotation(dir: &tempfile::TempDir) -> Vec<u8> {
        let path = dir.path().join(crate::annotations::FILE);
        let bytes = std::fs::read(&path).unwrap();
        let header = crate::annotations::REIDENTIFY_HEADER_BYTES;
        assert!(bytes.len() > header);
        std::fs::write(&path, &bytes[..header]).unwrap();
        bytes
    }

    fn check_short_parent(warm: bool, flight: bool) {
        use crate::history::{Flight, FlightOutcome, HistoryOptions};
        use crate::store::branching::readonly::authenticate_retained_generation;
        let (dir, store, owner, n) = summarized_parent();
        let history = store.history.as_ref().unwrap();
        if warm {
            assert_eq!(bulk_answer(&store, n), Some(false));
            let mut h = history.lock();
            let index = h
                .cache
                .iter()
                .position(|c| c.generation == owner && c.seq == n)
                .unwrap();
            if flight {
                // Simulate a completed reconstruction handed off without a cache entry.
                let snapshot = h.cache.remove(index).snap;
                let done = Arc::new(Flight::default());
                done.settle(FlightOutcome::Built(snapshot), false, true);
                let mut flights = h.flights.lock();
                assert!(flights.inflight.insert((owner, n), done).is_none());
                *flights.reading.entry(owner).or_default() += 1;
            }
        }
        let bytes = remove_annotation(&dir);
        {
            let h = history.lock();
            let entry = &h.gens[&owner];
            assert!(entry.base.seq < n - 1);
            assert_eq!(entry.end, n);
            let options = HistoryOptions::default();
            let limit = ReadLimit {
                options: &options,
                memory: Some(BYTES),
                held: 0,
            };
            let proven = authenticate_retained_generation(&store, entry, &limit, n).unwrap();
            assert_eq!(proven, n - 1);
            use crate::store::wal::{WalCursor, WalPoint};
            let mut cursor = WalCursor::open(
                &entry.dir.join("wal.log"),
                WalPoint {
                    seq: entry.base.seq,
                    offset: 0,
                },
            )
            .unwrap();
            while cursor.position().seq < n {
                cursor.next().unwrap().unwrap();
            }
            assert_eq!(cursor.position().seq, n);
        }
        assert_eq!(bulk_answer(&store, n), None, "unproven parent");
        assert_eq!(gap_answer(&store, n), None, "unproven child");
        assert_eq!(gap_answer(&store, n - 1), Some(false), "proven prefix");
        if !warm {
            assert!(
                !history
                    .lock()
                    .cache
                    .iter()
                    .any(|c| c.generation == owner && c.seq == n)
            );
        }
        std::fs::write(dir.path().join(crate::annotations::FILE), bytes).unwrap();
        assert_eq!(bulk_answer(&store, n), Some(false), "restored parent");
        assert_eq!(gap_answer(&store, n), Some(false), "restored child");
    }

    #[test]
    fn summarized_bulk_requires_the_proof_to_reach_the_parent() {
        check_short_parent(false, false);
    }

    #[test]
    fn cached_bulk_parent_requires_a_current_proof() {
        check_short_parent(true, false);
    }

    #[test]
    fn completed_bulk_parent_flight_requires_a_current_proof() {
        check_short_parent(true, true);
    }

    #[test]
    fn a_completed_flight_cannot_supply_a_different_generations_state() {
        use crate::history::{Flight, FlightOutcome};
        let (_dir, store, owner, n) = sealed_parent("urn:onto", false, true);
        // Simulate the handoff after the reader has reselected a different
        // owner. Only the generation matters here, so keep the requested seq.
        let mut foreign = (*store.snapshot()).clone();
        assert_ne!(
            crate::commit::generation_number(&foreign.generation.name),
            owner
        );
        foreign.commit = n;
        let flight = Arc::new(Flight::default());
        flight.settle(FlightOutcome::Built(Arc::new(foreign)), false, true);
        {
            let history = store.history.as_ref().unwrap().lock();
            let mut flights = history.flights.lock();
            assert!(flights.inflight.insert((owner, n), flight).is_none());
            *flights.reading.entry(owner).or_default() += 1;
        }
        assert_eq!(bulk_answer(&store, n), Some(true));
    }

    #[test]
    fn earlier_proven_prefix_does_not_replay_a_later_cached_tail() {
        use crate::store::wal::{WalCursor, WalPoint};
        let (_dir, store, owner, n) = summarized_parent();
        assert_eq!(bulk_answer(&store, n), Some(false));
        let path = {
            let h = store.history.as_ref().unwrap().lock();
            assert!(h.cache.iter().any(|c| c.generation == owner && c.seq == n));
            h.gens[&owner].dir.join("wal.log")
        };
        let mut cursor = WalCursor::open(&path, WalPoint { seq: 0, offset: 0 }).unwrap();
        while cursor.position().seq < n - 1 {
            cursor.next().unwrap().unwrap();
        }
        let end = cursor.position().offset;
        drop(cursor);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(end)
            .unwrap();
        assert_eq!(gap_answer(&store, n - 1), Some(false));
        assert_eq!(bulk_answer(&store, n), None);
    }

    #[test]
    fn open_generation_and_ordinary_builders_refuse_a_short_parent() {
        use std::sync::atomic::AtomicBool;
        let (dir, store, owner, n) = summarized_parent();
        assert_eq!(gap_answer(&store, n - 1), Some(false));
        {
            let h = store.history.as_ref().unwrap().lock();
            assert!(h.open.iter().any(|(number, _)| *number == owner));
            assert!(!h.cache.iter().any(|entry| entry.seq == n));
        }
        remove_annotation(&dir);
        let replay = Arc::new(AtomicBool::new(false));
        let observed = replay.clone();
        store.set_failpoint(
            "history-replay",
            Some(Arc::new(move |_| observed.store(true, Ordering::Relaxed))),
        );
        let options = crate::history::HistoryOptions::default();
        let at = At::Commit(n);
        assert!(matches!(
            store.snapshot_at(&at, &options),
            Err(Error::Corrupt(_))
        ));
        assert!(matches!(
            store.snapshot_at_limited(&at, &options, BYTES),
            Err(Error::Corrupt(_))
        ));
        assert_eq!(bulk_answer(&store, n), None);
        assert!(!replay.load(Ordering::Relaxed));
        let h = store.history.as_ref().unwrap().lock();
        assert!(!h.cache.iter().any(|entry| entry.seq == n));
        assert!(!h.flights.lock().inflight.contains_key(&(owner, n)));
    }

    #[test]
    fn a_short_gap_cannot_supply_a_witness_or_hide_a_later_one() {
        let (dir, store, _, n) = sealed_parent("urn:onto", false, true);
        assert_eq!(bulk_answer(&store, n), Some(true));
        remove_annotation(&dir);
        assert_eq!(bulk_answer(&store, n), None);
        let (dir, store, _, n) = sealed_parent("urn:other", false, false);
        add_bulk(&store, "urn:onto");
        assert_eq!(store.snapshot().commit, n + 2);
        remove_annotation(&dir);
        let at = |after, seq| {
            store
                .reasoning_inputs_changed(
                    store.dataset_id(),
                    after,
                    seq,
                    vec!["urn:onto".into()],
                    &|| Ok(()),
                )
                .unwrap()
        };
        assert_eq!(at(n - 1, n), None);
        assert_eq!(at(n, n + 2), Some(true));
        assert_eq!(at(n, n + 1), None);
        assert_eq!(at(n, n + 2), Some(true));
    }

    #[test]
    fn a_later_fenced_transaction_can_still_prove_an_annotated_commit() {
        let (dir, store, _, n) = sealed_parent("urn:other", true, false);
        remove_annotation(&dir);
        assert_eq!(gap_answer(&store, n - 1), Some(false));
        assert_eq!(bulk_answer(&store, n), Some(false));
    }

    #[test]
    fn pruning_a_warm_bulk_parent_invalidates_an_unchanged_head() {
        let (_dir, store, owner, n) = summarized_parent();
        assert_eq!(bulk_answer(&store, n), Some(false));
        store.set_retention(Default::default()).unwrap();
        assert!(
            !store
                .history
                .as_ref()
                .unwrap()
                .lock()
                .gens
                .contains_key(&owner)
        );
        assert_eq!(store.snapshot().commit, n + 1);
        assert_eq!(bulk_answer(&store, n), None);
    }

    #[test]
    fn cold_and_cached_proofs_preserve_the_first_caller_stop() {
        use std::cell::Cell;
        let (_dir, store, _, n) = summarized_parent();
        for _ in 0..2 {
            let initial = PROOF_POLLS.with(Cell::get);
            let fired = Cell::new(false);
            let expected = crate::Budget {
                kind: crate::BudgetKind::Rows,
                limit: 17,
                requested: 23,
            };
            let result = store.reasoning_inputs_changed_at(
                store.dataset_id(),
                n,
                n + 1,
                None,
                vec!["urn:onto".into()],
                &|| {
                    if PROOF_POLLS.with(Cell::get) > initial && !fired.replace(true) {
                        Err(Error::BudgetExceeded(expected))
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(
                matches!(result, Err(Error::BudgetExceeded(actual)) if actual == expected),
                "{result:?}"
            );
            assert!(fired.get());
            assert_eq!(bulk_answer(&store, n), Some(false));
        }
    }

    #[test]
    fn cold_preparation_obeys_the_remaining_budget_and_borrowed_stop() {
        use std::cell::Cell;

        let cancelled = Cell::new(false);
        let poll = || {
            if cancelled.get() {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        };
        let stop = Stop {
            poll: &poll,
            prepare: None,
        };
        let limit = ReadLimit {
            options: &stop,
            memory: Some(BYTES),
            held: BYTES - 4096,
        };
        let escaped = with_gap_control(limit, |gap| {
            assert!(matches!(
                gap.options.temporary(383),
                Err(Error::BudgetExceeded(_))
            ));
            let exact = gap.options.temporary(384).unwrap();
            assert_eq!(exact.used(), 384);
            assert!(matches!(exact.reserve(1), Err(Error::BudgetExceeded(_))));
            let mut cold = crate::store::cold::ColdBudget::new(gap).unwrap();
            cold.charge(4096 - 384).unwrap();
            let retained = exact.clone();
            let charge = cold.adopt_temporary(exact).unwrap();
            assert_eq!(charge, 384);
            assert_eq!(cold.available(), 0);
            assert!(matches!(cold.charge(1), Err(Error::BudgetExceeded(_))));
            retained.check().unwrap();
            drop(retained);
            cold.release(charge);
            assert_eq!(cold.available(), 384);
            cold.release(4096 - 384);
            let prep = gap.options.temporary(gap.remaining()).unwrap();
            assert_eq!(prep.limit(), 4096);
            assert!(matches!(prep.reserve(4096), Err(Error::BudgetExceeded(_))));
            let child = prep.temporary_with_controls(1024).unwrap();
            cancelled.set(true);
            assert!(matches!(prep.check(), Err(Error::Timeout)));
            assert!(matches!(child.check(), Err(Error::Timeout)));
            cancelled.set(false);
            child
        });
        assert!(escaped.check().is_err());
    }

    #[test]
    fn deadline_expires_before_a_held_log_lock_is_released() {
        let store = Store::in_memory(Default::default());
        update(
            &store,
            "INSERT DATA { GRAPH <urn:watched> { <urn:x> a <urn:T> } }",
        );
        store.flush_change_log().unwrap();
        let log = store.change_log().unwrap();
        let held = log.hold_inner_for_test();
        let (tx, rx) = std::sync::mpsc::channel();
        let result = std::thread::scope(|scope| {
            let s = &store;
            scope.spawn(move || {
                let deadline = Instant::now() + Duration::from_millis(50);
                let answer = s.reasoning_inputs_changed(
                    s.dataset_id(),
                    0,
                    1,
                    vec!["urn:watched".into()],
                    &|| {
                        if Instant::now() >= deadline {
                            Err(Error::Timeout)
                        } else {
                            Ok(())
                        }
                    },
                );
                tx.send(answer).unwrap();
            });
            let before_release = rx.recv_timeout(Duration::from_secs(3));
            drop(held);
            before_release
        });
        assert!(matches!(result, Ok(Err(Error::Timeout))), "{result:?}");
    }

    #[test]
    fn memo_skips_oversized_capacity_even_for_short_names() {
        let store = Store::in_memory(Default::default());
        update(
            &store,
            "INSERT DATA { GRAPH <urn:other> { <urn:x> a <urn:T> } }",
        );
        store.flush_change_log().unwrap();
        for (slots, bytes) in [(129, 16), (1, 4097)] {
            let mut names = Vec::with_capacity(slots);
            let mut name = String::with_capacity(bytes);
            name.push_str("urn:watch");
            names.push(name);
            let dataset = store.dataset_id();
            assert_eq!(
                store
                    .reasoning_inputs_changed(dataset, 0, 1, names, &|| Ok(()))
                    .unwrap(),
                Some(false)
            );
            let memo = MEMO.get_or_init(Default::default).lock();
            assert!(!memo.keys().any(|key| key.dataset == dataset));
        }
    }

    #[test]
    fn cold_source_block_is_refused_before_its_first_decode() {
        use crate::index::{BLOCK_ROWS, BlockCache};
        use crate::io::{RdfFormat, Source};
        use std::fmt::Write;
        let store = Store::in_memory(Default::default());
        let mut body = String::new();
        for i in 0..BLOCK_ROWS {
            writeln!(body, "<urn:s{i}> <urn:p> <urn:o> <urn:watched> .").unwrap();
        }
        store
            .load(&[Source::from_bytes(
                body.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let mut from = (*store.snapshot()).clone();
        let first = &from.perm(Perm::Gspo).blocks[0];
        assert_eq!(first.rows as usize, BLOCK_ROWS);
        let quad = Perm::Gspo.to_quad(&first.first);
        let mut tx = store.write();
        assert!(tx.delete(quad).unwrap());
        tx.commit().unwrap();
        let to = store.snapshot();
        assert!(to.delta.del[Perm::Spo.index()].contains(&Perm::Spo.to_key(&quad)));
        from.cache = Arc::new(BlockCache::new(8 << 20));
        let options = crate::history::HistoryOptions::default();
        let limit = ReadLimit {
            options: &options,
            memory: Some(BYTES),
            held: BYTES - (64 << 10),
        };
        let result = different(&from, &to, "urn:watched", limit);
        assert_eq!(from.cache.misses(), 0, "{result:?}");
        assert!(
            matches!(result, Err(Error::BudgetExceeded(_))),
            "{result:?}"
        );
        assert!(different(&from, &to, "urn:watched", ReadLimit { held: 0, ..limit }).unwrap());
        assert!(from.cache.misses() > 0);
    }

    #[test]
    fn cold_history_does_not_relock_the_vocabulary_after_measuring_it() {
        cancel_after_length(false);
    }

    #[test]
    fn cancelled_history_does_not_park_retiring_its_flight() {
        cancel_after_length(true);
    }

    fn cancel_after_length(hold_flights: bool) {
        use std::sync::{atomic::AtomicBool, mpsc};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                change_log: false,
                ..Default::default()
            },
        )
        .unwrap();
        update(
            &store,
            "INSERT DATA { GRAPH <urn:other> { <urn:x> a <urn:T> } }",
        );
        update(
            &store,
            "INSERT DATA { GRAPH <urn:other> { <urn:y> a <urn:T> } }",
        );
        let snap = store.snapshot();
        let flights = store.history.as_ref().unwrap().lock().flights.clone();
        let cancel = AtomicBool::new(false);
        let (ready, measured) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let (done, result) = mpsc::channel();
        let bound = Duration::from_secs(5);
        store.set_failpoint(
            "history-after-vocabulary-length",
            Some(Arc::new(move |_| {
                ready.send(()).unwrap();
                wait.lock().recv_timeout(bound).unwrap();
            })),
        );
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let read = store.reasoning_inputs_changed(
                    store.dataset_id(),
                    1,
                    2,
                    vec!["urn:watched".into()],
                    &|| {
                        if cancel.load(Ordering::Acquire) {
                            Err(Error::Cancelled)
                        } else {
                            Ok(())
                        }
                    },
                );
                done.send(read).unwrap();
            });
            measured.recv_timeout(bound).unwrap();
            let vocab = (!hold_flights).then(|| snap.generation.dvocab.write_guard_for_test());
            let table = hold_flights.then(|| flights.lock());
            cancel.store(true, Ordering::Release);
            resume.send(()).unwrap();
            let stopped = result.recv_timeout(bound);
            drop((vocab, table));
            assert!(matches!(stopped, Ok(Err(Error::Cancelled))), "{stopped:?}");
        });
        store.set_failpoint("history-after-vocabulary-length", None);
        // A later reader must be able to retire a deferred flight and rebuild.
        assert_eq!(
            store
                .reasoning_inputs_changed(
                    store.dataset_id(),
                    1,
                    2,
                    vec!["urn:watched".into()],
                    &|| Ok(())
                )
                .unwrap(),
            Some(false)
        );
    }

    #[test]
    fn retained_wal_refuses_transaction_growth_before_checksum() {
        use std::sync::atomic::AtomicBool;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                change_log: false,
                ..Default::default()
            },
        )
        .unwrap();
        update(
            &store,
            "INSERT DATA { GRAPH <urn:other> { <urn:x> a <urn:T> } }",
        );
        for (tag, n) in [("a", 12000), ("b", 15000)] {
            use std::fmt::Write;
            let mut body = String::from("INSERT DATA { GRAPH <urn:other> {");
            for i in 0..n {
                write!(body, " <urn:{tag}:{i}> <urn:p> {i} .").unwrap();
            }
            body.push_str(" } }");
            update(&store, &body);
        }
        assert_eq!(store.snapshot().commit, 3);
        let reached = Arc::new(AtomicBool::new(false));
        let seen = reached.clone();
        let observe = Arc::new(move |seq: u64, _: usize, _: usize| {
            if seq == 2 {
                seen.store(true, Ordering::Relaxed);
            }
        });
        let opts = crate::history::HistoryOptions::default();
        let limit = ReadLimit {
            options: &opts,
            memory: Some(512 << 10),
            held: 0,
        };
        let names = vec!["urn:watched".into()];
        let result = crate::commit::with_wal_crc_observer(observe, || {
            store.compare_inputs(&names, 2, limit)
        });
        assert!(
            matches!(result, Err(Error::BudgetExceeded(_))),
            "{result:?}"
        );
        assert!(!reached.load(Ordering::Relaxed));
    }
}
