//! A change feed: the commits after a given one, each with its net changes
//! ([`Store::changes`]).
//!
//! A page lists the commits after `after` in order, at most `max_commits` of them. Each
//! commit's changes are the quads it added and removed relative to its parent, the diff
//! of one commit. Within the retained generations' logs, one walk reads every commit of
//! the page. A bulk commit has no log records, so its changes come from comparing the
//! two states. Commits whose generations are gone are read from the change log
//! ([`ChangeLog`]). A client that saw commit `n` asks for the commits after `n`, so the
//! feed resumes from any commit either source holds.

use super::changelog::{ChangeCommit, LogCommit};
use super::diff::{Keys, OpenedStep, QuadKey, key_quad};
use super::*;
use crate::history::At;
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;
use std::time::Instant;

/// Options of [`Store::changes`].
#[derive(Clone)]
pub struct ChangesOptions {
    /// the most commits a page lists (at least one)
    pub max_commits: usize,
    /// The most changes a page lists, all its commits together (0: no limit). A page ends
    /// before the commit that would pass it, and a commit whose changes alone pass it is
    /// listed without them.
    pub max_quads: u64,
    pub cancel: Option<Arc<AtomicBool>>,
    pub deadline: Option<Instant>,
    /// The graphs the caller may read (`None`: every graph). Each commit lists only its
    /// changes in these graphs, and they alone count against `max_quads`.
    pub graphs: Option<Arc<crate::access::GraphAccess>>,
}

impl Default for ChangesOptions {
    fn default() -> ChangesOptions {
        ChangesOptions {
            max_commits: 100,
            max_quads: 0,
            cancel: None,
            deadline: None,
            graphs: None,
        }
    }
}

/// One commit of a change feed and its net changes relative to its parent.
pub struct CommitChanges {
    pub commit: CommitInfo,
    pub added: u64,
    pub removed: u64,
    /// `None` when the changes alone pass the page's limit
    changes: Option<Vec<(QuadKey, DiffOp)>>,
}

impl CommitChanges {
    /// Whether the changes are listed. A commit whose changes pass the limit is listed
    /// with its counts only, and a client reads the state at the commit instead.
    pub fn complete(&self) -> bool {
        self.changes.is_some()
    }

    /// The changes, removals first, then additions, each ordered by graph, subject,
    /// predicate and object (none when not [`complete`](Self::complete)).
    pub fn iter(&self) -> impl Iterator<Item = (DiffOp, Quad)> + '_ {
        self.changes
            .iter()
            .flatten()
            .filter_map(|(k, op)| key_quad(k).map(|q| (*op, q)))
    }

    /// The changes as vocabulary keys, in the order of [`iter`](Self::iter).
    pub(crate) fn keys(&self) -> impl Iterator<Item = (&QuadKey, DiffOp)> + '_ {
        self.changes.iter().flatten().map(|(k, op)| (k, *op))
    }

    fn from_net(commit: CommitInfo, net: FxHashMap<QuadKey, bool>) -> CommitChanges {
        let mut changes: Vec<(QuadKey, DiffOp)> = net
            .into_iter()
            .map(|(k, added)| (k, if added { DiffOp::Add } else { DiffOp::Remove }))
            .collect();
        changes
            .sort_unstable_by(|x, y| (x.1 == DiffOp::Add, &x.0).cmp(&(y.1 == DiffOp::Add, &y.0)));
        let added = changes.iter().filter(|c| c.1 == DiffOp::Add).count() as u64;
        CommitChanges {
            commit,
            added,
            removed: changes.len() as u64 - added,
            changes: Some(changes),
        }
    }

    /// A commit listed with its counts only.
    fn counts_only(commit: CommitInfo) -> CommitChanges {
        CommitChanges {
            commit,
            added: commit.inserted,
            removed: commit.deleted,
            changes: None,
        }
    }

    fn len(&self) -> u64 {
        self.changes.as_ref().map_or(0, |c| c.len() as u64)
    }
}

/// A page of a change feed.
pub struct ChangePage {
    /// the commit the page starts after
    pub after: u64,
    /// the head when the page was read
    pub head: CommitInfo,
    pub commits: Vec<CommitChanges>,
}

impl ChangePage {
    /// The commit the next page starts after: the last one listed.
    pub fn next(&self) -> u64 {
        self.commits.last().map_or(self.after, |c| c.commit.seq)
    }
}

/// Collects the commits of a page within its limits.
struct Page<'o> {
    o: &'o ChangesOptions,
    commits: Vec<CommitChanges>,
    listed: u64,
}

impl Page<'_> {
    /// Add a commit; `false` when the page is full (the commit is not added).
    fn push(&mut self, c: CommitChanges) -> bool {
        if self.commits.len() >= self.o.max_commits.max(1) {
            return false;
        }
        let max = self.o.max_quads;
        let c = if max > 0 && c.len() > max {
            CommitChanges::counts_only(c.commit)
        } else {
            c
        };
        if max > 0 && !self.commits.is_empty() && self.listed + c.len() > max {
            return false;
        }
        self.listed += c.len();
        self.commits.push(c);
        true
    }

    /// Add a commit under replay budget rules: when `allow_summary` is `false`, an exact
    /// commit whose quad count exceeds `max_quads` is never downgraded to counts-only; it
    /// stops the page to preserve any non-empty exact prefix, or returns
    /// [`Error::BudgetExceeded`] when it is the first commit on the page.
    fn push_replay(&mut self, c: CommitChanges, allow_summary: bool) -> Result<bool> {
        if allow_summary {
            return Ok(self.push(c));
        }
        if self.commits.len() >= self.o.max_commits.max(1) {
            return Ok(false);
        }
        let max = self.o.max_quads;
        if max > 0 && c.len() > max {
            if !self.commits.is_empty() {
                return Ok(false);
            }
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Rows,
                limit: max,
                requested: c.len(),
            }));
        }
        if max > 0 && !self.commits.is_empty() && self.listed + c.len() > max {
            return Ok(false);
        }
        self.listed += c.len();
        self.commits.push(c);
        Ok(true)
    }

    fn full(&self) -> bool {
        self.commits.len() >= self.o.max_commits.max(1)
    }
}

impl ChangesOptions {
    pub(super) fn check(&self) -> Result<()> {
        self.diff_options(0).check()
    }

    fn diff_options(&self, max_quads: u64) -> DiffOptions {
        DiffOptions {
            graph: None,
            max_quads,
            cancel: self.cancel.clone(),
            deadline: self.deadline,
            graphs: self.graphs.clone(),
            terms: None,
        }
    }
}

impl Store {
    /// The commits after commit `after`, each with its net changes, in order: a page of
    /// at most `o.max_commits` commits (none when `after` is the head). `after` must be
    /// readable, like every commit listed: a commit past the head is
    /// [`Error::NotFound`]. The commits the write-ahead logs no longer hold are read
    /// from the change log, and a commit neither has is [`Error::HistoryGone`]. A page
    /// ends early where one source does, so the next page reads from the other or
    /// reports the commit that cannot be read.
    pub fn changes(&self, after: u64, o: &ChangesOptions) -> Result<ChangePage> {
        // protections that depend on the data would need the view of every commit
        if o.graphs
            .as_ref()
            .and_then(|a| a.triples.as_ref())
            .is_some_and(|t| t.hides() && !t.state_independent())
        {
            return Err(Error::NotPermitted(
                "the change feed is not available to a caller whose protections depend on \
                 the data (classes or patterns); the diff between two commits is"
                    .into(),
            ));
        }
        let head = self.head_commit();
        if after > head.seq {
            return Err(Error::NotFound(format!(
                "no commit {after} (head is {})",
                head.seq
            )));
        }
        let mut page = Page {
            o,
            commits: Vec::new(),
            listed: 0,
        };
        let last = head
            .seq
            .min(after.saturating_add(o.max_commits.max(1) as u64));
        if after == head.seq {
            return Ok(ChangePage {
                after,
                head,
                commits: Vec::new(),
            });
        }
        let meta = |seq: u64| {
            self.commit(seq)
                .ok_or_else(|| Error::NotFound(format!("commit {seq} is not in the catalog")))
        };
        let Some(hist) = &self.history else {
            // in-memory: the kept states, commit by commit
            for s in after + 1..=last {
                let d = match self.diff(&At::Commit(s - 1), &At::Commit(s), &o.diff_options(0)) {
                    Ok(d) => d,
                    Err(e) if page.commits.is_empty() => {
                        return match self.changes_from_log(after, last, head, o)? {
                            Some(p) => Ok(p),
                            None => Err(e),
                        };
                    }
                    Err(_) => break,
                };
                let c = CommitChanges {
                    commit: d.to.commit,
                    added: d.added,
                    removed: d.removed,
                    changes: Some(d.changes),
                };
                if !page.push(c) {
                    break;
                }
            }
            return Ok(ChangePage {
                after,
                head,
                commits: page.commits,
            });
        };
        // the page stays within one atomically planned and opened readable range
        let steps = match self.plan_and_open_changes(after, last)? {
            Ok((_planned_last, steps)) => steps,
            Err(seq) => {
                // the write-ahead logs no longer hold the next commit: the change log may
                if let Some(p) = self.changes_from_log(after, last, head, o)? {
                    return Ok(p);
                }
                let h = hist.lock();
                return Err(self.history_gone(&h, seq, head.seq, None, self.commit(seq)));
            }
        };
        for step in steps {
            match step {
                OpenedStep::Log {
                    generation_no,
                    generation: gen_,
                    mut cursor,
                    after: a,
                    through,
                } => {
                    let mut keys = Keys::new(&gen_);
                    let mut local: FxHashMap<[Id; 4], bool> = FxHashMap::default();
                    let view = o.graphs.as_ref().filter(|a| !a.reads_everything());
                    let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
                    loop {
                        let Some((seq, txn)) = cursor.next()? else {
                            return Err(Error::Corrupt(format!(
                                "the log of generation {generation_no} ends before commit {through}"
                            )));
                        };
                        if seq > a && seq <= through {
                            let ddo = o.diff_options(0);
                            ddo.check()?;
                            local.clear();
                            for d in txn.as_chunks::<WAL_REC>().0 {
                                if !wal_is_quad(d[0]) {
                                    continue;
                                }
                                match local.entry(wal::record_quad(d)) {
                                    Entry::Occupied(e) => {
                                        e.remove();
                                    }
                                    Entry::Vacant(e) => {
                                        e.insert(d[0] == WAL_INSERT);
                                    }
                                }
                            }
                            let mut net: FxHashMap<QuadKey, bool> = FxHashMap::default();
                            for (q, added) in local.drain() {
                                let k = keys.quad(&q)?;
                                // a graph view lists the changes of its graphs only
                                if view.is_some_and(|a| {
                                    !super::diff::visible_key(a, &mut readable, &k)
                                }) {
                                    continue;
                                }
                                net.insert(k, added);
                            }
                            if !page.push(CommitChanges::from_net(meta(seq)?, net)) {
                                return Ok(ChangePage {
                                    after,
                                    head,
                                    commits: page.commits,
                                });
                            }
                        }
                        if seq >= through {
                            break;
                        }
                    }
                }
                OpenedStep::Compare { a, b } => {
                    // a single bulk commit (b == a + 1): compare its two states
                    let max = o.max_quads;
                    let c = match self.diff(&At::Commit(a), &At::Commit(b), &o.diff_options(max)) {
                        Ok(d) => CommitChanges {
                            commit: d.to.commit,
                            added: d.added,
                            removed: d.removed,
                            changes: Some(d.changes),
                        },
                        Err(Error::BudgetExceeded(_)) => CommitChanges::counts_only(meta(b)?),
                        Err(e) => return Err(e),
                    };
                    if !page.push(c) {
                        break;
                    }
                }
            }
            if page.full() {
                break;
            }
        }
        Ok(ChangePage {
            after,
            head,
            commits: page.commits,
        })
    }

    /// Read a replay page strictly from retained generations (or in-memory history),
    /// never silently falling back to the change log and keeping request `max_quads`
    /// budgets distinct from missing history.
    pub(super) fn replay_page_from_generations(
        &self,
        after: u64,
        last: u64,
        o: &ChangesOptions,
        allow_summary: bool,
    ) -> Result<Vec<CommitChanges>> {
        if o.graphs
            .as_ref()
            .and_then(|a| a.triples.as_ref())
            .is_some_and(|t| t.hides() && !t.state_independent())
        {
            return Err(Error::NotPermitted(
                "the change feed is not available to a caller whose protections depend on \
                 the data (classes or patterns); the diff between two commits is"
                    .into(),
            ));
        }
        o.check()?;
        let mut page = Page {
            o,
            commits: Vec::new(),
            listed: 0,
        };
        let meta = |seq: u64| {
            self.commit(seq)
                .ok_or_else(|| Error::NotFound(format!("commit {seq} is not in the catalog")))
        };
        let Some(hist) = &self.history else {
            for s in after + 1..=last {
                o.check()?;
                let d = match self.diff(&At::Commit(s - 1), &At::Commit(s), &o.diff_options(0)) {
                    Ok(d) => d,
                    Err(e) if page.commits.is_empty() => return Err(e),
                    Err(e @ (Error::Cancelled | Error::Timeout)) => return Err(e),
                    Err(_) => break,
                };
                let c = CommitChanges {
                    commit: d.to.commit,
                    added: d.added,
                    removed: d.removed,
                    changes: Some(d.changes),
                };
                if !page.push_replay(c, allow_summary)? {
                    break;
                }
            }
            return Ok(page.commits);
        };
        let steps = match self.plan_and_open_changes(after, last)? {
            Ok((_planned_last, steps)) => steps,
            Err(seq) => {
                let head = self.snapshot().commit;
                let h = hist.lock();
                return Err(self.history_gone(&h, seq, head, None, self.commit(seq)));
            }
        };
        for step in steps {
            match step {
                OpenedStep::Log {
                    generation_no,
                    generation: gen_,
                    mut cursor,
                    after: a,
                    through,
                } => {
                    let mut keys = Keys::new(&gen_);
                    let mut local: FxHashMap<[Id; 4], bool> = FxHashMap::default();
                    let view = o.graphs.as_ref().filter(|a| !a.reads_everything());
                    let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
                    loop {
                        let Some((seq, txn)) = cursor.next()? else {
                            return Err(Error::Corrupt(format!(
                                "the log of generation {generation_no} ends before commit {through}"
                            )));
                        };
                        if seq > a && seq <= through {
                            o.check()?;
                            local.clear();
                            for d in txn.as_chunks::<WAL_REC>().0 {
                                if !wal_is_quad(d[0]) {
                                    continue;
                                }
                                match local.entry(wal::record_quad(d)) {
                                    Entry::Occupied(e) => {
                                        e.remove();
                                    }
                                    Entry::Vacant(e) => {
                                        e.insert(d[0] == WAL_INSERT);
                                    }
                                }
                            }
                            let mut net: FxHashMap<QuadKey, bool> = FxHashMap::default();
                            for (q, added) in local.drain() {
                                let k = keys.quad(&q)?;
                                if view.is_some_and(|a| {
                                    !super::diff::visible_key(a, &mut readable, &k)
                                }) {
                                    continue;
                                }
                                net.insert(k, added);
                            }
                            if !page.push_replay(
                                CommitChanges::from_net(meta(seq)?, net),
                                allow_summary,
                            )? {
                                return Ok(page.commits);
                            }
                        }
                        if seq >= through {
                            break;
                        }
                    }
                }
                OpenedStep::Compare { a, b } => {
                    o.check()?;
                    let max = o.max_quads;
                    let c = match self.diff(&At::Commit(a), &At::Commit(b), &o.diff_options(max)) {
                        Ok(d) => CommitChanges {
                            commit: d.to.commit,
                            added: d.added,
                            removed: d.removed,
                            changes: Some(d.changes),
                        },
                        Err(Error::BudgetExceeded(budget)) => {
                            if !allow_summary {
                                if !page.commits.is_empty() {
                                    break;
                                }
                                return Err(Error::BudgetExceeded(budget));
                            }
                            CommitChanges::counts_only(meta(b)?)
                        }
                        Err(e) => return Err(e),
                    };
                    if !page.push_replay(c, allow_summary)? {
                        break;
                    }
                }
            }
            if page.full() {
                break;
            }
        }
        Ok(page.commits)
    }

    /// Read a replay page strictly from the change log, keeping storage summaries
    /// distinct from request `max_quads` budgets.
    pub(super) fn replay_page_from_changelog(
        &self,
        after: u64,
        last: u64,
        o: &ChangesOptions,
        allow_summary: bool,
    ) -> Result<Option<Vec<CommitChanges>>> {
        if o.graphs
            .as_ref()
            .and_then(|a| a.triples.as_ref())
            .is_some_and(|t| t.hides() && !t.state_independent())
        {
            return Err(Error::NotPermitted(
                "the change feed is not available to a caller whose protections depend on \
                 the data (classes or patterns); the diff between two commits is"
                    .into(),
            ));
        }
        o.check()?;
        let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) else {
            return Ok(None);
        };
        log.flush(false)?;
        let mut page = Page {
            o,
            commits: Vec::new(),
            listed: 0,
        };
        let view = o.graphs.as_ref().filter(|a| !a.reads_everything());
        let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
        let ddo = o.diff_options(0);
        let meta = |c: &ChangeCommit| self.commit(c.seq).unwrap_or_else(|| c.info());
        let mut next = after + 1;
        while next <= last && !page.full() {
            let mut summary: Option<Arc<ChangeCommit>> = None;
            log.commits(next, last, &mut || ddo.check(), &mut |e| match e {
                LogCommit::Changes(c, changes) => {
                    let mut net: FxHashMap<QuadKey, bool> = FxHashMap::default();
                    for (add, k) in changes {
                        if view.is_some_and(|a| !super::diff::visible_key(a, &mut readable, &k)) {
                            continue;
                        }
                        net.insert(k, add);
                    }
                    if !page.push_replay(CommitChanges::from_net(meta(&c), net), allow_summary)? {
                        return Ok(false);
                    }
                    next = c.seq + 1;
                    Ok(!page.full())
                }
                LogCommit::Summary(c) => {
                    summary = Some(c);
                    Ok(false)
                }
                LogCommit::Missing => Ok(false),
            })?;
            let Some(c) = summary else {
                break;
            };
            let max = o.max_quads;
            let d = self.diff(
                &At::Commit(c.seq - 1),
                &At::Commit(c.seq),
                &o.diff_options(max),
            );
            let cc = match d {
                Ok(d) => CommitChanges {
                    commit: d.to.commit,
                    added: d.added,
                    removed: d.removed,
                    changes: Some(d.changes),
                },
                Err(e @ (Error::Cancelled | Error::Timeout)) => return Err(e),
                Err(Error::BudgetExceeded(budget)) => {
                    if !allow_summary {
                        if !page.commits.is_empty() {
                            break;
                        }
                        return Err(Error::BudgetExceeded(budget));
                    }
                    CommitChanges::counts_only(meta(&c))
                }
                Err(_) => {
                    if !allow_summary {
                        if !page.commits.is_empty() {
                            break;
                        }
                        return Ok(None);
                    }
                    CommitChanges::counts_only(meta(&c))
                }
            };
            if !page.push_replay(cc, allow_summary)? {
                break;
            }
            next = c.seq + 1;
        }
        if page.commits.is_empty() {
            return Ok(None);
        }
        Ok(Some(page.commits))
    }

    /// A page read from the change log, for commits whose generations are gone. It
    /// ends before the first commit the log does not record, and is `None` when the
    /// log does not record the commit after `after`. A bulk commit too large to record
    /// is compared between its two states while they are kept, and is otherwise listed
    /// with its counts only.
    fn changes_from_log(
        &self,
        after: u64,
        last: u64,
        head: CommitInfo,
        o: &ChangesOptions,
    ) -> Result<Option<ChangePage>> {
        let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) else {
            return Ok(None);
        };
        log.flush(false)?;
        let mut page = Page {
            o,
            commits: Vec::new(),
            listed: 0,
        };
        let view = o.graphs.as_ref().filter(|a| !a.reads_everything());
        let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
        let ddo = o.diff_options(0);
        let meta = |c: &ChangeCommit| self.commit(c.seq).unwrap_or_else(|| c.info());
        let mut next = after + 1;
        while next <= last && !page.full() {
            // a summary is resolved outside the scan, which holds the log's lock
            let mut summary: Option<Arc<ChangeCommit>> = None;
            log.commits(next, last, &mut || ddo.check(), &mut |e| match e {
                LogCommit::Changes(c, changes) => {
                    let mut net: FxHashMap<QuadKey, bool> = FxHashMap::default();
                    for (add, k) in changes {
                        // a graph view lists the changes of its graphs only
                        if view.is_some_and(|a| !super::diff::visible_key(a, &mut readable, &k)) {
                            continue;
                        }
                        net.insert(k, add);
                    }
                    if !page.push(CommitChanges::from_net(meta(&c), net)) {
                        return Ok(false);
                    }
                    next = c.seq + 1;
                    Ok(!page.full())
                }
                LogCommit::Summary(c) => {
                    summary = Some(c);
                    Ok(false)
                }
                LogCommit::Missing => Ok(false),
            })?;
            let Some(c) = summary else {
                break;
            };
            let max = o.max_quads;
            let d = self.diff(
                &At::Commit(c.seq - 1),
                &At::Commit(c.seq),
                &o.diff_options(max),
            );
            let cc = match d {
                Ok(d) => CommitChanges {
                    commit: d.to.commit,
                    added: d.added,
                    removed: d.removed,
                    changes: Some(d.changes),
                },
                Err(e @ (Error::Cancelled | Error::Timeout)) => return Err(e),
                Err(_) => CommitChanges::counts_only(meta(&c)),
            };
            if !page.push(cc) {
                break;
            }
            next = c.seq + 1;
        }
        if page.commits.is_empty() {
            return Ok(None);
        }
        Ok(Some(ChangePage {
            after,
            head,
            commits: page.commits,
        }))
    }
}
