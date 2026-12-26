//! The id-level changes of commits ([`Store::commit_deltas`]), which incremental views
//! read (spec F13 §3.1).
//!
//! While a reader holds a [`DeltaSubscription`], every commit made through the
//! write-ahead log that fits the ring leaves its changes, as generation ids, in
//! memory before it is published. A reader that keeps up therefore gets each commit's
//! changes without decoding a term. Without a subscription the commit path does one
//! atomic load and nothing else. Commits the ring does not hold, such as bulk commits
//! and commits older than its capacity, are read from the change feed
//! ([`Store::changes`]), whose vocabulary keys are mapped to the ids of the current
//! generation.

use super::changes::{Controlled, Detail};
use super::diff::QuadKey;
use super::*;
use rustc_hash::FxHashMap;
use std::collections::VecDeque;
use std::collections::hash_map::Entry;

/// The most commits the ring keeps.
const RING_COMMITS: usize = 4096;
/// The most changes the ring keeps, all its commits together.
const RING_CHANGES: usize = 4 << 20;

struct RingEntry {
    seq: u64,
    generation: Arc<Generation>,
    changes: Vec<(u8, [Id; 4])>,
}

/// Recent commits' changes, kept while someone subscribes.
#[derive(Default)]
pub(crate) struct Ring {
    subscribers: Arc<AtomicUsize>,
    inner: Arc<Mutex<RingInner>>,
}

#[derive(Default)]
struct RingInner {
    entries: VecDeque<Arc<RingEntry>>,
    changes: usize,
}

impl Ring {
    /// Keep commit `seq`'s changes `log` (in log order, ids of `generation`) when
    /// someone subscribes.
    pub(crate) fn noted(&self, seq: u64, generation: &Arc<Generation>, log: &[(u8, [Id; 4])]) {
        if self.subscribers.load(Ordering::Acquire) == 0 {
            return;
        }
        self.note_bounded(seq, generation, log, RING_CHANGES);
    }

    fn note_bounded(
        &self,
        seq: u64,
        generation: &Arc<Generation>,
        log: &[(u8, [Id; 4])],
        limit: usize,
    ) {
        // An oversized commit leaves a hole. Readers must replay it or report
        // lost history, never consume a partial transaction.
        if log.len() > limit {
            return;
        }
        let entry = Arc::new(RingEntry {
            seq,
            generation: generation.clone(),
            changes: log.to_vec(),
        });
        let mut inner = self.inner.lock();
        // The last reader may have disconnected while we copied the log.
        if self.subscribers.load(Ordering::Acquire) == 0 {
            return;
        }
        // a commit older than the newest kept one cannot follow it (a reopened writer)
        if inner.entries.back().is_some_and(|e| e.seq >= seq) {
            inner.entries.clear();
            inner.changes = 0;
        }
        inner.changes += log.len();
        inner.entries.push_back(entry);
        while inner.entries.len() > RING_COMMITS || inner.changes > limit {
            if let Some(e) = inner.entries.pop_front() {
                inner.changes -= e.changes.len();
            }
        }
    }

    /// Look for a possible match in the raw records of a complete range of recent
    /// commits. Only entry handles are copied before the caller controls the walk.
    pub(super) fn probe_raw(
        &self,
        generation: &Arc<Generation>,
        range: std::ops::RangeInclusive<u64>,
        limit: crate::history::ReadLimit<'_>,
        step: &impl Fn() -> Result<()>,
        matches: &impl Fn([Id; 4]) -> bool,
    ) -> Result<Option<bool>> {
        let inner = limit.lock(&self.inner)?;
        let end = *range.end();
        let start = inner
            .entries
            .partition_point(|entry| entry.seq < *range.start());
        let count = inner
            .entries
            .len()
            .saturating_sub(start)
            .min(range.clone().count());
        limit.check((count * size_of::<Arc<RingEntry>>()) as u64)?;
        let entries: Vec<_> = inner.entries.range(start..start + count).cloned().collect();
        drop(inner);
        for (seq, entry) in range.zip(entries) {
            step()?;
            if entry.seq != seq || !Arc::ptr_eq(&entry.generation, generation) {
                return Ok(None);
            }
            for &(_, quad) in &entry.changes {
                step()?;
                if matches(quad) {
                    return Ok(Some(true));
                }
            }
            if seq == end {
                return Ok(Some(false));
            }
        }
        Ok(None)
    }
}

/// Keeps the ring of recent changes filled until it is dropped.
pub struct DeltaSubscription {
    inner: std::sync::Weak<Mutex<RingInner>>,
    subscribers: Arc<AtomicUsize>,
}

impl Drop for DeltaSubscription {
    fn drop(&mut self) {
        let Some(ring) = self.inner.upgrade() else {
            return;
        };
        let mut inner = ring.lock();
        if self.subscribers.fetch_sub(1, Ordering::AcqRel) == 1 {
            let old = std::mem::take(&mut *inner);
            drop(inner);
            drop(old);
        }
    }
}

/// One commit's net changes as ids of the page's generation.
#[derive(Clone, Debug)]
pub struct CommitDelta {
    pub seq: u64,
    /// the quads the commit removed
    pub removed: Vec<[Id; 4]>,
    /// the quads the commit added
    pub added: Vec<[Id; 4]>,
    /// False for a counts-only commit or a change whose terms the current
    /// generation does not hold.
    pub complete: bool,
}

/// A page of [`Store::commit_deltas`].
pub struct DeltaPage {
    pub after: u64,
    /// the snapshot whose generation the ids belong to, at the head when the page was read
    pub snapshot: Arc<Snapshot>,
    pub commits: Vec<CommitDelta>,
}

impl DeltaPage {
    /// The commit the next page starts after: the last one listed.
    pub fn next(&self) -> u64 {
        self.commits.last().map_or(self.after, |c| c.seq)
    }
}

/// The net effect of a log of changes: `true` adds the quad.
fn net(log: &[(u8, [Id; 4])], o: &Controlled<'_>) -> Result<FxHashMap<[Id; 4], bool>> {
    let mut m: FxHashMap<[Id; 4], bool> = FxHashMap::default();
    for (i, (op, q)) in log.iter().enumerate() {
        if i.is_multiple_of(1024) {
            o.check()?;
        }
        match m.entry(*q) {
            Entry::Occupied(e) => {
                e.remove();
            }
            Entry::Vacant(e) => {
                e.insert(*op == WAL_INSERT);
            }
        }
    }
    Ok(m)
}

/// The vocabulary key of a stored id of `generation` (`None` for ids that are the same
/// in every generation: inline values and blank nodes).
fn gen_key(generation: &Generation, id: Id) -> Option<Vec<u8>> {
    match id.tag() {
        Tag::Vocab => generation.vocab.get(generation.vocab.rank_or_end(id)),
        Tag::Delta => generation.dvocab.get(id.payload()),
        _ => None,
    }
}

/// An id of `from`'s generation as an id of `to`, or `None` when `to` lacks the term.
fn translate(from: &Generation, to: &Snapshot, id: Id) -> Option<Id> {
    match id.tag() {
        Tag::Vocab | Tag::Delta => to.lookup_key(&gen_key(from, id)?),
        _ => Some(id),
    }
}

/// A quad key's id in `snap` (the default graph's key is empty).
fn key_id(snap: &Snapshot, k: &[u8], graph: bool) -> Option<Id> {
    if graph && k.is_empty() {
        return Some(Id::DEFAULT_GRAPH);
    }
    let t = crate::id::key_to_term(k);
    snap.lookup_term(&t)
}

fn key_quad(snap: &Snapshot, k: &QuadKey) -> Option<[Id; 4]> {
    Some([
        key_id(snap, &k[1], false)?,
        key_id(snap, &k[2], false)?,
        key_id(snap, &k[3], false)?,
        key_id(snap, &k[0], true)?,
    ])
}

impl Store {
    /// Keep the changes of the commits made from now on in memory, as ids, until the
    /// subscription is dropped, so that [`commit_deltas`](Self::commit_deltas) reads
    /// them without decoding terms.
    pub fn subscribe_deltas(&self) -> DeltaSubscription {
        let _guard = self.deltas.inner.lock();
        self.deltas.subscribers.fetch_add(1, Ordering::AcqRel);
        DeltaSubscription {
            subscribers: self.deltas.subscribers.clone(),
            inner: Arc::downgrade(&self.deltas.inner),
        }
    }

    /// Whether the ring of recent changes holds every commit after `after`, so that
    /// [`Store::commit_deltas`] reads them without the change feed. The feed waits for the
    /// writer, so a caller that holds the writer lock asks here first.
    pub fn recent_deltas_reach(&self, after: u64) -> bool {
        let head = self.snapshot().commit;
        if after >= head {
            return after == head;
        }
        let inner = self.deltas.inner.lock();
        let start = inner.entries.partition_point(|e| e.seq <= after);
        let held = inner
            .entries
            .iter()
            .skip(start)
            .zip(after + 1..=head)
            .take_while(|(e, seq)| e.seq == *seq)
            .count();
        held as u64 == head - after
    }

    /// The commits after commit `after` with their net changes as ids of the current
    /// generation, in order (spec F13 §3.1). A page holds at most `o.max_commits`
    /// commits and is read from the ring of recent changes when it holds them, and from
    /// the change feed ([`changes`](Self::changes)) otherwise. A commit whose changes are
    /// not listed, or whose terms the current generation lacks, is `complete: false`, and
    /// a reader then compares states instead. Graph-restricted reads use the change
    /// feed so that visibility is checked before applying the quad limit.
    pub fn commit_deltas(&self, after: u64, o: &ChangesOptions) -> Result<DeltaPage> {
        self.read_commit_deltas(
            after,
            &Controlled {
                options: o,
                cancellation: None,
            },
        )
    }

    /// [`commit_deltas`](Self::commit_deltas) that also ends with every cancellation source
    /// and the deadline of `control`.
    #[doc(hidden)]
    pub fn commit_deltas_with(
        &self,
        after: u64,
        o: &ChangesOptions,
        control: &crate::task::Control,
    ) -> Result<DeltaPage> {
        let flag = crate::task::Cancellation::from_flags([control.cancel.flag()]);
        let cancellation = match control.cancel.sources() {
            Some(sources) => flag.combine(sources),
            None => flag,
        };
        let options = ChangesOptions {
            deadline: match (o.deadline, control.deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
            ..o.clone()
        };
        self.read_commit_deltas(
            after,
            &Controlled {
                options: &options,
                cancellation: Some(&cancellation),
            },
        )
    }

    fn read_commit_deltas(&self, after: u64, controlled: &Controlled<'_>) -> Result<DeltaPage> {
        let o = controlled.options;
        controlled.check()?;
        let snap = self.snapshot();
        let head = snap.commit;
        let mut page = DeltaPage {
            after,
            snapshot: snap.clone(),
            commits: Vec::new(),
        };
        if after > head {
            return Err(Error::NotFound(format!(
                "no commit {after} (head is {head})"
            )));
        }
        if after == head {
            return Ok(page);
        }
        let max = o.max_commits.max(1);
        if o.graphs.is_none() {
            // Pin only a contiguous prefix. No decoding, cancellation callbacks
            // or dictionary lookups may block a publisher on the ring mutex.
            let entries: Vec<_> = {
                let wo = controlled.write_options();
                let inner = crate::budgeted::Control::lock(&wo, &self.deltas.inner)?;
                let start = inner.entries.partition_point(|e| e.seq <= after);
                inner
                    .entries
                    .iter()
                    .skip(start)
                    .take(max)
                    .zip(after + 1..=head)
                    .take_while(|(e, seq)| e.seq == *seq)
                    .map(|(e, _)| e.clone())
                    .collect()
            };
            let mut listed = 0;
            for e in entries {
                controlled.check()?;
                let changes = net(&e.changes, controlled)?;
                let count = changes.len() as u64;
                let complete = match o.detail(listed, count) {
                    Detail::Full => true,
                    Detail::Summary => false,
                    Detail::NextPage => break,
                };
                let mut d = CommitDelta {
                    seq: e.seq,
                    removed: Vec::new(),
                    added: Vec::new(),
                    complete,
                };
                if complete {
                    listed += count;
                    for (i, (q, add)) in changes.into_iter().enumerate() {
                        if i.is_multiple_of(1024) {
                            controlled.check()?;
                        }
                        let q = if e.generation.uid == snap.generation.uid {
                            Some(q)
                        } else {
                            (|| {
                                Some([
                                    translate(&e.generation, &snap, q[0])?,
                                    translate(&e.generation, &snap, q[1])?,
                                    translate(&e.generation, &snap, q[2])?,
                                    translate(&e.generation, &snap, q[3])?,
                                ])
                            })()
                        };
                        match q {
                            Some(q) if add => d.added.push(q),
                            Some(q) => d.removed.push(q),
                            None => d.complete = false,
                        }
                    }
                }
                page.commits.push(d);
            }
        }
        if !page.commits.is_empty() {
            return Ok(page);
        }
        let changes = self.changes_controlled(after, controlled)?;
        for c in changes.commits {
            if c.commit.seq > head {
                break;
            }
            let mut d = CommitDelta {
                seq: c.commit.seq,
                removed: Vec::new(),
                added: Vec::new(),
                complete: c.complete(),
            };
            for (i, (k, op)) in c.keys().enumerate() {
                if i.is_multiple_of(1024) {
                    controlled.check()?;
                }
                match key_quad(&snap, k) {
                    Some(q) if op == DiffOp::Add => d.added.push(q),
                    Some(q) => d.removed.push(q),
                    None => d.complete = false,
                }
            }
            page.commits.push(d);
        }
        Ok(page)
    }
}

impl Snapshot {
    /// This snapshot as it was before the changes `added` and `removed` (net changes that
    /// lead to it, as ids of its generation): a view for reading the state before a
    /// commit without materializing it from history. Its caches start empty and it
    /// reads as commit `commit`. Changes that do not fit this snapshot, such as an
    /// addition it does not hold, are left out.
    pub fn before_changes(
        &self,
        added: &[[Id; 4]],
        removed: &[[Id; 4]],
        commit: u64,
    ) -> Result<Snapshot> {
        self.before_changes_with(added, removed, commit, &crate::task::Control::none())
    }

    /// [`before_changes`](Self::before_changes) that ends with the cancellation or the
    /// deadline of `control`, which it checks on every 1024th change.
    #[doc(hidden)]
    pub fn before_changes_with(
        &self,
        added: &[[Id; 4]],
        removed: &[[Id; 4]],
        commit: u64,
        control: &crate::task::Control,
    ) -> Result<Snapshot> {
        let mut delta = self.delta.clone();
        let spo = Perm::Spo.index();
        for (i, q) in added.iter().enumerate() {
            if i.is_multiple_of(1024) {
                control.check()?;
            }
            let k = Perm::Spo.to_key(q);
            if delta.ins[spo].contains(&k) {
                apply(&self.generation, &mut delta, q, false, false);
            } else if !delta.del[spo].contains(&k)
                && self.perm(Perm::Spo).contains(&self.cache, &k)?
            {
                apply(&self.generation, &mut delta, q, false, true);
            }
        }
        for (i, q) in removed.iter().enumerate() {
            if i.is_multiple_of(1024) {
                control.check()?;
            }
            let k = Perm::Spo.to_key(q);
            if delta.del[spo].contains(&k) {
                apply(&self.generation, &mut delta, q, true, true);
            } else if !delta.ins[spo].contains(&k)
                && !self.perm(Perm::Spo).contains(&self.cache, &k)?
            {
                apply(&self.generation, &mut delta, q, true, false);
            }
        }
        Ok(Snapshot {
            delta,
            counts: Default::default(),
            cacheable: false,
            historical: true,
            mask: None,
            commit,
            ..self.clone()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert(store: &Store, objects: &str) {
        crate::sparql::update::update(
            store,
            &format!("INSERT DATA {{ <urn:s> <urn:p> {objects} }}"),
            &Default::default(),
        )
        .unwrap();
    }

    #[test]
    fn cached_and_replayed_limits_agree_across_compaction_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        let first = store.subscribe_deltas();
        let last = store.subscribe_deltas();
        insert(&store, "1, 2");
        insert(&store, "3");
        insert(&store, "4, 5, 6, 7");
        insert(&store, "8");
        let old = Arc::downgrade(&store.deltas.inner.lock().entries[0]);
        drop(first);
        assert!(old.upgrade().is_some());
        let check = |store: &Store| {
            let page = |after, max_commits, max_quads| {
                store
                    .commit_deltas(
                        after,
                        &ChangesOptions {
                            max_commits,
                            max_quads,
                            ..Default::default()
                        },
                    )
                    .unwrap()
                    .commits
                    .into_iter()
                    .map(|d| (d.seq, d.complete, d.added.len(), d.removed.len()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(page(0, 0, 0), [(1, true, 2, 0)]);
            assert_eq!(page(0, 4, 2), [(1, true, 2, 0)]);
            assert_eq!(
                page(0, 4, 3),
                [(1, true, 2, 0), (2, true, 1, 0), (3, false, 0, 0)]
            );
            assert_eq!(page(2, 4, 1), [(3, false, 0, 0), (4, true, 1, 0)]);
            assert_eq!(page(2, 4, 0), [(3, true, 4, 0), (4, true, 1, 0)]);
            let cancelled = ChangesOptions {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..Default::default()
            };
            assert!(matches!(
                store.commit_deltas(0, &cancelled),
                Err(Error::Cancelled)
            ));
            let mut source = crate::task::Control::none();
            source.cancel = source
                .cancel
                .with_sources(crate::task::Cancellation::from_check(|| true));
            let flag = crate::task::Control::none();
            flag.cancel.cancel();
            for control in [&source, &flag] {
                assert!(matches!(
                    store.commit_deltas_with(0, &Default::default(), control),
                    Err(Error::Cancelled)
                ));
                let controlled = Controlled {
                    options: &Default::default(),
                    cancellation: control.cancel.sources(),
                };
                if controlled.cancellation.is_some() {
                    assert!(matches!(
                        store.changes_controlled(0, &controlled),
                        Err(Error::Cancelled)
                    ));
                }
            }
            let late = crate::task::Control {
                deadline: Some(std::time::Instant::now()),
                ..crate::task::Control::none()
            };
            assert!(matches!(
                store.commit_deltas_with(0, &Default::default(), &late),
                Err(Error::Timeout)
            ));
            let expired = ChangesOptions {
                deadline: Some(std::time::Instant::now()),
                ..Default::default()
            };
            assert!(matches!(
                store.commit_deltas(0, &expired),
                Err(Error::Timeout)
            ));
        };
        check(&store);
        store.compact().unwrap();
        check(&store);
        drop(last);
        assert!(old.upgrade().is_none());
        assert_eq!(store.deltas.inner.lock().changes, 0);
        check(&store);
        drop(store);
        check(&Store::open(dir.path(), Default::default()).unwrap());
    }

    #[test]
    fn only_live_readers_pin_a_disconnected_generation() {
        let store = Store::in_memory(Default::default());
        let first = store.subscribe_deltas();
        let second = store.subscribe_deltas();
        let previous = Store::in_memory(Default::default()).snapshot();
        let generation = Arc::downgrade(&previous.generation);
        store.deltas.noted(1, &previous.generation, &[]);
        drop(previous);
        drop(first);
        assert!(generation.upgrade().is_some());
        drop(second);
        assert!(generation.upgrade().is_none());
        let _next = store.subscribe_deltas();
        assert!(store.deltas.inner.lock().entries.is_empty());
    }

    #[test]
    fn subscriptions_do_not_bypass_graph_visibility_or_accept_future_cursors() {
        use crate::access::{GraphAccess, Graphs};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        let subscription = store.subscribe_deltas();
        insert(&store, "1, 2");
        let options = ChangesOptions {
            max_quads: 1,
            graphs: Some(Arc::new(GraphAccess::graphs(
                Graphs::none(),
                Graphs::none(),
            ))),
            ..Default::default()
        };
        let check = || {
            let page = store.commit_deltas(0, &options).unwrap();
            assert_eq!(page.next(), 1);
            assert!(page.commits[0].complete);
            assert!(page.commits[0].added.is_empty());
            assert!(matches!(
                store.commit_deltas(2, &options),
                Err(Error::NotFound(_))
            ));
        };
        check();
        drop(subscription);
        check();
    }

    #[test]
    fn lag_does_not_skip_an_unreadable_commit() {
        let store = Store::in_memory(StoreOptions {
            change_log: false,
            ..Default::default()
        });
        let _reader = store.subscribe_deltas();
        insert(&store, "1");
        insert(&store, "2");
        let generation = store.snapshot().generation.clone();
        // Fill the ring without requiring thousands of actual writes.
        for seq in 3..=RING_COMMITS as u64 + 1 {
            store.deltas.noted(seq, &generation, &[]);
        }
        assert_eq!(store.deltas.inner.lock().entries.front().unwrap().seq, 2);
        assert!(matches!(
            store.commit_deltas(0, &Default::default()),
            Err(Error::HistoryGone(_))
        ));
        assert_eq!(
            store.commit_deltas(1, &Default::default()).unwrap().next(),
            2
        );
    }

    #[test]
    fn oversized_commit_leaves_a_gap_and_never_displaces_its_prefix() {
        let store = Store::in_memory(Default::default());
        let _reader = store.subscribe_deltas();
        let g = store.snapshot().generation.clone();
        let row = (WAL_INSERT, [Id::DEFAULT_GRAPH; 4]);
        store.deltas.note_bounded(1, &g, &[row], 2);
        store.deltas.note_bounded(2, &g, &[row; 3], 2);
        store.deltas.note_bounded(3, &g, &[row], 2);
        let options = crate::history::HistoryOptions::default();
        let limit = crate::history::ReadLimit {
            options: &options,
            held: 0,
            memory: None,
        };
        assert_eq!(store.deltas.inner.lock().changes, 2);
        assert_eq!(
            store
                .deltas
                .probe_raw(&g, 1..=3, limit, &|| Ok(()), &|_| false)
                .unwrap(),
            None
        );
    }

    #[test]
    fn recent_deltas_reach_only_over_a_complete_ring() {
        let store = Store::in_memory(Default::default());
        insert(&store, "1");
        let reader = store.subscribe_deltas();
        let start = store.snapshot().commit;
        assert!(store.recent_deltas_reach(start));
        assert!(!store.recent_deltas_reach(start + 1));
        // the commit before the subscription left nothing in the ring
        assert!(!store.recent_deltas_reach(start - 1));
        insert(&store, "2");
        insert(&store, "3");
        assert!(store.recent_deltas_reach(start));
        assert!(store.recent_deltas_reach(start + 1));
        assert!(!store.recent_deltas_reach(start - 1));
        // a hole ends the reach of the commits before it
        store.deltas.inner.lock().entries.remove(0);
        assert!(!store.recent_deltas_reach(start));
        assert!(store.recent_deltas_reach(start + 1));
        drop(reader);
    }

    #[test]
    fn raw_probe_releases_the_publication_lock_before_scanning() {
        let store = Store::in_memory(Default::default());
        let _reader = store.subscribe_deltas();
        insert(&store, "1");
        let options = crate::history::HistoryOptions::default();
        let limit = crate::history::ReadLimit {
            options: &options,
            held: 0,
            memory: Some(4096),
        };
        let result = store
            .deltas
            .probe_raw(
                &store.snapshot().generation,
                1..=1,
                limit,
                &|| Ok(()),
                &|_| store.deltas.inner.try_lock().is_some(),
            )
            .unwrap();
        assert_eq!(result, Some(true));
    }
}
