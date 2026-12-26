//! Views maintained inside the commit (spec F13 §3.3): the hook through which the views'
//! runtime runs its passes on a commit that has passed its guard and is not yet written.
//!
//! The order of a commit with such views is the write guard, the views' passes, the
//! write-ahead log's records and their synchronization, the publication of the
//! snapshot, and the publication of the views. The passes read a candidate snapshot
//! that nobody else sees. A crash after the log is synchronized loses no commit and no
//! view, since a view's state is derived and recovers from its checkpoint and the
//! commits after it. A commit that fails after the passes drops them, and the views
//! evaluate again from the state that stays published.
//!
//! The passes hold their circuits until the commit is published, so a reader of the new
//! commit waits for the view of that commit instead of reading the one before it. The
//! hook runs under the writer lock, so an implementation never waits for a lock whose
//! holder may wait for the writer.

use super::*;
use std::sync::Weak;

/// A commit as the views' runtime sees it before it is written.
pub struct CommitCandidate<'a> {
    /// the published state the commit starts from
    pub base: &'a Arc<Snapshot>,
    /// the state the commit leads to, at the commit's own number
    pub snapshot: Arc<Snapshot>,
    /// the commit's changes in log order, or `None` for a bulk commit, which lists none
    pub changes: Option<&'a [(u8, [Id; 4])]>,
    /// the net number of changes
    pub net_changes: u64,
    /// The writer's options. Its cancellation and deadline end the passes and the waits
    /// before them, and the write then fails as it does elsewhere.
    pub opts: &'a crate::guard::WriteOptions,
}

/// How many log records [`CommitCandidate::net`] reads between two checks of the writer's
/// cancellation.
const CHECK_EVERY: usize = 1024;

impl CommitCandidate<'_> {
    /// The net changes, the added quads first. `None` when they are not listed, when more
    /// than `max` quads differ from the base at the end or at any point of the log, or
    /// when `admit` refuses the memory. `admit` is told the bytes that are held in all
    /// before they are allocated. An error is the writer's cancellation or deadline.
    #[allow(clippy::type_complexity)]
    pub fn net(
        &self,
        max: usize,
        admit: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Option<(Vec<[Id; 4]>, Vec<[Id; 4]>)>> {
        use sparkles_budget::sizes;
        self.opts.check()?;
        let Some(log) = self.changes else {
            return Ok(None);
        };
        if self.net_changes > max as u64 {
            return Ok(None);
        }
        let quad = size_of::<[Id; 4]>();
        let table = |cap| sizes::table_bytes(cap, size_of::<([Id; 4], bool)>());
        let mut ends: rustc_hash::FxHashMap<[Id; 4], bool> = Default::default();
        // the table's own size, which `capacity` understates after removals
        let mut cap = 0;
        for (i, (op, q)) in log.iter().enumerate() {
            if i % CHECK_EVERY == CHECK_EVERY - 1 {
                self.opts.check()?;
            }
            // the log holds effective changes only, so a second change of a quad undoes
            // the first
            if ends.remove(q).is_some() {
                continue;
            }
            if ends.len() == max {
                return Ok(None);
            }
            if ends.len() == ends.capacity() {
                // the old table lives until its entries have moved to the new one
                let grown = sizes::table_grown(cap, cap, 1);
                if !admit((table(cap) + table(grown)) as u64) {
                    return Ok(None);
                }
                ends.reserve(1);
                cap = cap.max(ends.capacity());
            }
            ends.insert(*q, *op == WAL_INSERT);
        }
        let adds = ends.values().filter(|add| **add).count();
        if !admit((table(cap) + ends.len() * quad) as u64) {
            return Ok(None);
        }
        let mut added = Vec::with_capacity(adds);
        let mut removed = Vec::with_capacity(ends.len() - adds);
        for (i, (q, add)) in ends.iter().enumerate() {
            if i % CHECK_EVERY == CHECK_EVERY - 1 {
                self.opts.check()?;
            }
            if *add { &mut added } else { &mut removed }.push(*q);
        }
        drop(ends);
        admit(((added.capacity() + removed.capacity()) * quad) as u64);
        Ok(Some((added, removed)))
    }
}

/// The runtime that maintains views inside commits ([`Store::set_commit_views`]).
pub trait CommitViews: Send + Sync {
    /// Whether any view is maintained at commit now. Every commit asks, so it must not
    /// block.
    fn active(&self) -> bool;
    /// Run the passes of the views over `candidate`, which the commit publishes next. An
    /// error refuses the commit. The writer lock is held, and the wake-ups of the memory
    /// pool's waiters are deferred until it is released, since a waiter's callback may
    /// write to this store.
    fn maintain(
        &self,
        store: &Store,
        candidate: &CommitCandidate<'_>,
    ) -> Result<Box<dyn CommitViewPass>>;
}

/// Passes that ran for a commit that is not yet published. Dropping it without
/// [`published`](Self::published) means that the commit failed.
pub trait CommitViewPass {
    /// The commit is durable and readers see it as `snapshot`: publish the views of it.
    fn published(self: Box<Self>, snapshot: &Arc<Snapshot>);
}

/// The installed runtime, held weakly since the runtime's owner also owns the store.
pub(super) type Installed = arc_swap::ArcSwapOption<Weak<dyn CommitViews>>;

impl Store {
    /// Install the runtime that maintains views inside commits. A store without one
    /// does a single atomic load for each commit.
    #[doc(hidden)]
    pub fn set_commit_views(&self, views: Weak<dyn CommitViews>) {
        self.commit_views.store(Some(Arc::new(views)));
    }

    /// The runtime of the views maintained at commit, when there are any. A commit asks
    /// once, before it runs anything, since the answer also decides whether it defers the
    /// wake-ups of memory waiters.
    pub(super) fn active_commit_views(&self) -> Option<Arc<dyn CommitViews>> {
        let installed = self.commit_views.load();
        let views = installed.as_ref()?.upgrade()?;
        views.active().then_some(views)
    }
}

impl WriteTxn<'_> {
    /// The state this transaction leads to at commit `seq`, before anything of it is
    /// written. It is a transaction's view, so its index views know that they do not
    /// cover the changes.
    fn candidate(&self, seq: u64) -> Arc<Snapshot> {
        let mut snapshot = self.view();
        snapshot.commit = seq;
        snapshot.derived = self.base.derived.clone();
        Arc::new(snapshot)
    }

    /// Run the passes of the views maintained at commit over this transaction.
    pub(super) fn maintain_views(
        &self,
        views: Option<&dyn CommitViews>,
    ) -> Result<Option<Box<dyn CommitViewPass>>> {
        let Some(views) = views else {
            return Ok(None);
        };
        // A refusal that is already certain costs no pass, and no evaluation of the views
        // again after it.
        self.check_storage()?;
        self.publication_message()?;
        views
            .maintain(
                self.store,
                &CommitCandidate {
                    base: &self.base,
                    snapshot: self.candidate(self.guard.head.seq + 1),
                    changes: Some(&self.log),
                    net_changes: self.net_ins.saturating_add(self.net_del),
                    opts: &self.opts,
                },
            )
            .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::WriteOptions;
    use parking_lot::Mutex;
    use std::sync::atomic::AtomicBool;

    type Probe = Box<dyn Fn(&CommitCandidate<'_>) + Send + Sync>;

    /// Shows each commit's candidate to a test.
    struct Probing(Mutex<Probe>);

    struct Nothing;

    impl CommitViewPass for Nothing {
        fn published(self: Box<Self>, _: &Arc<Snapshot>) {}
    }

    impl CommitViews for Probing {
        fn active(&self) -> bool {
            true
        }
        fn maintain(
            &self,
            _: &Store,
            candidate: &CommitCandidate<'_>,
        ) -> Result<Box<dyn CommitViewPass>> {
            (self.0.lock())(candidate);
            Ok(Box::new(Nothing))
        }
    }

    fn probed(
        probe: impl Fn(&CommitCandidate<'_>) + Send + Sync + 'static,
    ) -> (Store, Arc<Probing>) {
        let s = Store::in_memory(StoreOptions::default());
        let views = Arc::new(Probing(Mutex::new(Box::new(probe))));
        let weak: Weak<dyn CommitViews> = Arc::downgrade(&(views.clone() as Arc<dyn CommitViews>));
        s.set_commit_views(weak);
        (s, views)
    }

    /// Commit `n` inserts, and `undone` more that the same transaction deletes again.
    fn commit(s: &Store, n: usize, undone: usize, o: WriteOptions) -> Result<()> {
        let mut t = s.write_with(CommitKind::Update, o);
        let mut quads = Vec::new();
        for i in 0..n + undone {
            let quad = oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked(format!("urn:s{i}")),
                oxrdf::NamedNode::new_unchecked("urn:p"),
                oxrdf::NamedNode::new_unchecked("urn:o"),
                oxrdf::GraphName::DefaultGraph,
            );
            let ids = t.encode_quad(&quad, &mut Default::default())?;
            t.insert(ids)?;
            quads.push(ids);
        }
        for ids in &quads[n..] {
            t.delete(*ids)?;
        }
        t.commit().map(drop)
    }

    /// The net changes are collected under a bound that holds at every record, with each
    /// allocation announced before it is made.
    #[test]
    fn the_net_changes_grow_under_their_bound() {
        let seen = Arc::new(AtomicBool::new(false));
        let done = seen.clone();
        let (s, _views) = probed(move |c| {
            assert_eq!(c.net_changes, 5000);
            let mut asked = Vec::new();
            let net = c
                .net(8000, &mut |bytes| {
                    asked.push(bytes);
                    true
                })
                .unwrap();
            let (added, removed) = net.expect("within the bound");
            assert_eq!((added.len(), removed.len()), (5000, 0));
            assert!(asked.len() > 5, "the memory is asked for as it grows");
            let steps = &asked[..asked.len() - 2];
            assert!(steps.windows(2).all(|w| w[0] < w[1]), "{asked:?}");
            assert!(*asked.last().unwrap() >= 5000 * 32);

            // the net number of changes is known before anything is collected
            let mut calls = 0;
            let mut count = |_| {
                calls += 1;
                true
            };
            assert!(c.net(4999, &mut count).unwrap().is_none());
            assert_eq!(calls, 0);
            // changes that the transaction undoes later count while they stand
            assert!(c.net(5500, &mut |_| true).unwrap().is_none());

            // a refusal ends the collection at once
            let limit = asked[3];
            let mut most = 0;
            let refused = c.net(8000, &mut |bytes| {
                most = most.max(bytes);
                bytes < limit
            });
            assert!(refused.unwrap().is_none());
            assert_eq!(most, limit);
            done.store(true, Ordering::Release);
        });
        commit(&s, 5000, 1000, WriteOptions::default()).unwrap();
        assert!(seen.load(Ordering::Acquire));
    }

    /// The writer's cancellation ends the collection between two records.
    #[test]
    fn a_cancelled_writer_collects_no_net_changes() {
        let flag = Arc::new(AtomicBool::new(false));
        let cancel = flag.clone();
        let (s, _views) = probed(move |c| {
            let mut asked = 0;
            let r = c.net(usize::MAX, &mut |_| {
                asked += 1;
                cancel.store(true, Ordering::Release);
                true
            });
            assert!(matches!(r, Err(Error::Cancelled)));
            assert!(asked < 12, "the collection went on for {asked} allocations");
        });
        let o = WriteOptions {
            cancellation: Some(crate::task::Cancellation::from_flags([flag])),
            ..Default::default()
        };
        let e = commit(&s, 50_000, 0, o).unwrap_err();
        assert!(matches!(e, Error::Cancelled), "{e}");
        assert_eq!(s.snapshot().commit, 0);
    }
}
