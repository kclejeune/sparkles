//! Named snapshots and the commit history.

use crate::Dataset;
use crate::annotations::Annotation;
use crate::commit::{AnnotatedCommit, CommitInfo, CommitPage, CommitRange};
use crate::error::{Error, Result};
use crate::history::{At, HistoryStatus, NamedSnapshot, SnapshotOptions, TickReport};
use crate::store::{
    ChangePage, ChangesOptions, Diff, DiffOptions, HistoryPeriods, HistoryQuery, HistoryResult,
};
use std::time::{Duration, Instant};

/// The dataset's named snapshots (from [`Dataset::snapshots`]).
#[derive(Clone)]
pub struct Snapshots {
    pub(crate) ds: Dataset,
}

impl Snapshots {
    /// Every named snapshot.
    pub fn list(&self) -> Vec<NamedSnapshot> {
        self.ds.store().snapshots()
    }

    /// The snapshot `name`, if there is one.
    pub fn get(&self, name: &str) -> Option<NamedSnapshot> {
        self.ds.store().named_snapshot(name)
    }

    /// Pin commit `at` under `name`. Returns the snapshot and whether it was created:
    /// `false` when `name` already pins that commit. A name that pins another commit
    /// fails with [`Error::Conflict`].
    pub fn create(
        &self,
        name: &str,
        at: &At,
        opts: &SnapshotOptions,
    ) -> Result<(NamedSnapshot, bool)> {
        self.ds.store().create_snapshot_opts(name, at, opts)
    }

    /// Pin a commit and keep a full-text index for it on disk.
    pub fn create_with_text(
        &self,
        name: &str,
        at: &At,
        opts: &SnapshotOptions,
        controls: &crate::history::HistoryOptions,
    ) -> Result<(NamedSnapshot, bool)> {
        self.ds
            .store()
            .create_snapshot_with_text_controlled(name, at, opts, controls)
    }

    /// Compact the named snapshot into a base generation without retaining its old log.
    pub fn rebase(&self, name: &str, ctl: &crate::task::Control) -> Result<NamedSnapshot> {
        self.ds.store().rebase_snapshot(name, ctl)
    }

    /// Rebuild a named snapshot's full-text index.
    pub fn rebuild_text(
        &self,
        name: &str,
        controls: &crate::history::HistoryOptions,
    ) -> Result<NamedSnapshot> {
        self.ds.store().rebuild_snapshot_text(name, controls)
    }

    /// Drop a named snapshot's full-text index while keeping its RDF pin.
    pub fn drop_text(&self, name: &str) -> Result<bool> {
        self.ds.store().drop_snapshot_text(name)
    }

    /// Remove the snapshot `name`; whether it existed.
    pub fn delete(&self, name: &str) -> Result<bool> {
        self.ds.store().delete_snapshot(name)
    }
}

/// A commit as `/$/commits/{ds}/{reference}` names it: `head`, a commit number (`7` or
/// `commit:7`), or a commit IRI (`urn:x-sparkles:commit:{dataset id}:{seq}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitRef {
    Head,
    Seq(u64),
    Iri(String),
}

impl std::str::FromStr for CommitRef {
    type Err = Error;

    fn from_str(s: &str) -> Result<CommitRef> {
        if s == "head" {
            return Ok(CommitRef::Head);
        }
        if let Ok(n) = s.strip_prefix("commit:").unwrap_or(s).parse() {
            return Ok(CommitRef::Seq(n));
        }
        if crate::store::parse_commit_iri(s).is_some() {
            return Ok(CommitRef::Iri(s.to_string()));
        }
        Err(Error::invalid(format!("invalid commit reference '{s}'")))
    }
}

/// A commit with its annotation (message and change digest). Its serde form is the
/// commit's members plus `message` and `digest` when it has them.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CommitDetail {
    pub commit: CommitInfo,
    pub annotation: Option<Annotation>,
}

impl serde::Serialize for CommitDetail {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        AnnotatedCommit {
            commit: &self.commit,
            annotation: self.annotation.as_ref(),
        }
        .serialize(s)
    }
}

/// The dataset's commit history (from [`Dataset::history`]).
#[derive(Clone)]
pub struct History {
    pub(crate) ds: Dataset,
}

impl History {
    /// Prepare the selected physical snapshot within a per-read memory cap.
    ///
    /// This trusted low-level read returns RDF state without preparing access masks
    /// or query guards. The cap covers history preparation, not subsequent queries.
    /// Inherited branch selectors return their usual inherited-commit error; use
    /// [`Self::snapshot_at_with_branch_limited`] on the owning dataset to follow them.
    pub fn snapshot_at_limited(
        &self,
        at: &At,
        options: &crate::history::HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(
        std::sync::Arc<crate::store::Snapshot>,
        crate::history::Resolved,
    )> {
        self.ds
            .store()
            .snapshot_at_limited(at, options, max_memory_bytes)
    }

    /// Prepare an exact physical view of a retained branch in this dataset family.
    ///
    /// Call on the owning dataset's history handle. Inherited selectors follow
    /// retained origins under the same cap and return the actual branch UUID.
    /// This is trusted physical access, with the same scope as
    /// [`Self::snapshot_at_limited`]. A refusal never retries an unbounded read.
    pub fn snapshot_at_with_branch_limited(
        &self,
        branch: &Dataset,
        at: &At,
        options: &crate::history::HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(
        std::sync::Arc<crate::store::Snapshot>,
        crate::history::Resolved,
        uuid::Uuid,
    )> {
        self.ds.store().snapshot_at_with_branch_limited(
            branch.store(),
            at,
            options,
            max_memory_bytes,
        )
    }

    /// What history is kept: the reconstructable commits, the retention window, the
    /// catalog horizon and the cache.
    pub fn status(&self) -> HistoryStatus {
        self.ds.store().history()
    }

    /// The commits that no retained state holds and that a read reconstructs from the
    /// change log, as ascending inclusive ranges. [`status`](Self::status) lists the
    /// others.
    pub fn reconstructable_from_log(&self) -> Result<Vec<(u64, u64)>> {
        self.ds.store().reconstructable_from_log()
    }

    /// One commit with its annotation. `Ok(None)` when there is no such commit (after
    /// the head, or an IRI of another dataset); [`Error::NotFound`] when its metadata is
    /// no longer retained.
    pub fn commit(&self, reference: &CommitRef) -> Result<Option<CommitDetail>> {
        let store = self.ds.store();
        let head = store.head_commit().seq;
        let seq = match reference {
            CommitRef::Head => head,
            CommitRef::Seq(n) => *n,
            CommitRef::Iri(iri) => match crate::store::parse_commit_iri(iri) {
                Some((id, n)) if id == store.dataset_id() => n,
                _ => return Ok(None),
            },
        };
        if seq > head {
            return Ok(None);
        }
        let commit = store.commit(seq).ok_or_else(|| {
            Error::NotFound(format!(
                "commit metadata before {} is no longer retained",
                seq + 1
            ))
        })?;
        Ok(Some(CommitDetail {
            commit,
            annotation: store.annotation(seq),
        }))
    }

    /// A page of commit metadata (newest first for [`CommitRange::Latest`] and
    /// [`CommitRange::Before`], oldest first for [`CommitRange::After`]).
    pub fn commits(&self, range: CommitRange, limit: usize) -> CommitPage {
        self.ds.store().commits(range, limit)
    }

    /// The annotation (message and change digest) of commit `seq`, if it has one.
    pub fn annotation(&self, seq: u64) -> Option<Annotation> {
        self.ds.store().annotation(seq)
    }

    /// The quads added and removed between two states.
    pub fn diff(&self, from: &At, to: &At, opts: &DiffOptions) -> Result<Diff> {
        self.ds.store().diff(from, to, opts)
    }

    /// The change feed: the changes of the commits after `after`.
    pub fn changes(&self, after: u64, opts: &ChangesOptions) -> Result<ChangePage> {
        self.ds.store().changes(after, opts)
    }

    /// The change feed of one graph: the commits after `after` that touch `graph`. The
    /// page's [`next`](ChangePage::next) counts every commit of the dataset.
    pub fn graph_changes(
        &self,
        after: u64,
        graph: &oxrdf::GraphName,
        opts: &ChangesOptions,
    ) -> Result<ChangePage> {
        self.ds.store().graph_changes(after, graph, opts)
    }

    /// Block until a commit after `after` is published, and return the new head, or
    /// `None` once `timeout` has passed.
    pub fn wait_for_commit(&self, after: u64, timeout: Duration) -> Option<u64> {
        use std::future::Future;
        use std::task::{Context, Poll, Wake, Waker};
        struct Unpark(std::thread::Thread);
        impl Wake for Unpark {
            fn wake(self: std::sync::Arc<Self>) {
                self.0.unpark();
            }
        }
        let deadline = Instant::now() + timeout;
        let mut rx = self.ds.store().subscribe_commits();
        let waker = Waker::from(std::sync::Arc::new(Unpark(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        loop {
            let head = *rx.borrow_and_update();
            if head > after {
                return Some(head);
            }
            let changed = rx.changed();
            let mut changed = std::pin::pin!(changed);
            loop {
                match changed.as_mut().poll(&mut cx) {
                    Poll::Ready(Ok(())) => break,
                    Poll::Ready(Err(_)) => return None,
                    Poll::Pending => {
                        let now = Instant::now();
                        if now >= deadline {
                            return None;
                        }
                        std::thread::park_timeout(deadline - now);
                    }
                }
            }
        }
    }

    /// The history of matching quads: when each was added and removed.
    pub fn query(&self, q: &HistoryQuery) -> Result<HistoryResult> {
        self.ds.store().history_changes(q)
    }

    /// The periods of matching quads: the ranges of commits during which each held.
    pub fn periods(&self, q: &HistoryQuery) -> Result<HistoryPeriods> {
        self.ds.store().history_periods(q)
    }

    /// Drop the commit records that the catalog horizon no longer keeps; how many.
    pub fn prune(&self) -> Result<u64> {
        self.ds.store().prune_commits()
    }

    /// Take the named snapshots that the dataset's schedules make due, and expire old
    /// ones. The server calls this from its periodic loop; an embedder calls it when it
    /// likes.
    pub fn tick(&self) -> Result<TickReport> {
        self.ds.store().history_tick()
    }
}
