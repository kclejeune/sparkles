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
}

impl CommitCandidate<'_> {
    /// The net changes, the added quads first, or `None` when they are not listed.
    #[allow(clippy::type_complexity)]
    pub fn net(&self) -> Option<(Vec<[Id; 4]>, Vec<[Id; 4]>)> {
        let mut ends: rustc_hash::FxHashMap<[Id; 4], bool> = Default::default();
        for (op, q) in self.changes? {
            // the log holds effective changes only, so a second change of a quad undoes
            // the first
            if ends.remove(q).is_none() {
                ends.insert(*q, *op == WAL_INSERT);
            }
        }
        let (mut added, mut removed) = (Vec::new(), Vec::new());
        for (q, add) in ends {
            if add { &mut added } else { &mut removed }.push(q);
        }
        Some((added, removed))
    }
}

/// The runtime that maintains views inside commits ([`Store::set_commit_views`]).
pub trait CommitViews: Send + Sync {
    /// Whether any view is maintained at commit now. Every commit asks, so it must not
    /// block.
    fn active(&self) -> bool;
    /// Run the passes of the views over `candidate`, which the commit publishes next. An
    /// error refuses the commit. The writer lock is held.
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

    /// The runtime of the views maintained at commit, when there are any.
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
    pub(super) fn maintain_views(&self) -> Result<Option<Box<dyn CommitViewPass>>> {
        let Some(views) = self.store.active_commit_views() else {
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
                },
            )
            .map(Some)
    }
}
