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
//!
//! [`Store::graph_changes`] is the feed of one graph. It lists only the commits that
//! touch the graph, which it finds with the change log's index, and its cursor counts
//! every commit of the dataset.

use super::changelog::{ChangeCommit, LogCommit, LogFilter};
use super::diff::{Keys, OpenedStep, QuadKey, graph_key, key_quad};
use super::*;
use crate::history::At;
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;
use std::time::Instant;

/// The most commits one page of [`Store::graph_changes`] reads. A graph that few commits
/// touch gets short pages that move the cursor, and not one long read.
const GRAPH_COMMITS: u64 = 65_536;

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
    /// `added` and `removed` are the whole commit's, not those of the graphs asked for
    whole: bool,
}

impl CommitChanges {
    /// Whether the changes are listed. A commit whose changes pass the limit is listed
    /// with its counts only, and a client reads the state at the commit instead.
    pub fn complete(&self) -> bool {
        self.changes.is_some()
    }

    /// Whether `added` and `removed` count the changes of the whole commit, in every
    /// graph. That is all that is known of a commit whose changes were not read.
    pub fn counts_whole_commit(&self) -> bool {
        self.whole
    }

    /// The changes, removals first, then additions, each ordered by graph, subject,
    /// predicate and object (none when not [`complete`](Self::complete)).
    pub fn iter(&self) -> impl Iterator<Item = (DiffOp, Quad)> + '_ {
        self.changes
            .iter()
            .flatten()
            .filter_map(|(k, op)| key_quad(k).map(|q| (*op, q)))
    }

    /// The largest decoded change estimate, before cloning or formatting
    /// any of its terms. Nested triple keys include their expansion space.
    #[doc(hidden)]
    pub fn largest_change_bytes(&self) -> u64 {
        self.keys()
            .map(|(k, _)| super::changelog::quad_bytes(k))
            .max()
            .unwrap_or(0)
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
            whole: false,
        }
    }

    fn from_diff(d: Diff) -> CommitChanges {
        CommitChanges {
            commit: d.to.commit,
            added: d.added,
            removed: d.removed,
            changes: Some(d.changes),
            whole: false,
        }
    }

    /// A commit's changes in one graph, whose counts are exact however many there are.
    fn from_counted(commit: CommitInfo, c: super::diff::Counted) -> CommitChanges {
        match c.changes {
            Some(net) => CommitChanges::from_net(commit, net),
            None => CommitChanges {
                commit,
                added: c.added,
                removed: c.removed,
                changes: None,
                whole: false,
            },
        }
    }

    /// A commit listed with its counts only.
    fn counts_only(commit: CommitInfo) -> CommitChanges {
        CommitChanges {
            commit,
            added: commit.inserted,
            removed: commit.deleted,
            changes: None,
            whole: true,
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
    /// the last commit read, which a feed of one graph may not have listed
    read: u64,
}

impl ChangePage {
    fn new(after: u64, head: CommitInfo, commits: Vec<CommitChanges>) -> ChangePage {
        ChangePage {
            after,
            head,
            read: commits.last().map_or(after, |c| c.commit.seq),
            commits,
        }
    }

    /// The commit the next page starts after: the last one read. It is the last one
    /// listed, except in the feed of one graph ([`Store::graph_changes`]), which passes
    /// over the commits that do not touch the graph.
    pub fn next(&self) -> u64 {
        self.read
    }

    /// Keep the first `n` commits, so that the next page starts with the one after them.
    pub fn truncate(&mut self, n: usize) {
        if let Some(c) = self.commits.get(n) {
            self.read = c.commit.seq - 1;
            self.commits.truncate(n);
        }
    }
}

/// What decides which commits [`Store::changes`] can read, apart from the head: the
/// ranges the retained states cover, whether the change log is on, and how many times it
/// dropped recorded commits. History that a compaction, a retention trim, a released pin
/// or hold, or a change-log setting or trim makes unreadable changes it, so a page read
/// under one value may stand for a later read only while the head and this value are
/// both the same. A change that leaves readable history as it was can change it as well.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ChangesReadable {
    ranges: Vec<(u64, u64)>,
    log: Option<(bool, u64)>,
}

/// Collects the commits of a page within its limits.
struct Page<'o> {
    o: &'o ChangesOptions,
    commits: Vec<CommitChanges>,
    listed: u64,
    /// The page is of one graph, so a commit past the limit keeps the counts of the
    /// graph's changes, and not the commit's.
    graph: bool,
}

impl<'o> Page<'o> {
    fn new(o: &'o ChangesOptions) -> Self {
        Self {
            o,
            commits: Vec::new(),
            listed: 0,
            graph: false,
        }
    }

    fn of_graph(o: &'o ChangesOptions) -> Self {
        Self {
            graph: true,
            ..Self::new(o)
        }
    }

    /// Add a commit; `false` when the page is full (the commit is not added).
    fn push(&mut self, c: CommitChanges) -> bool {
        if self.commits.len() >= self.o.max_commits.max(1) {
            return false;
        }
        let c = match self.o.detail(self.listed, c.len()) {
            Detail::Summary if self.graph => CommitChanges { changes: None, ..c },
            Detail::Summary => CommitChanges::counts_only(c.commit),
            Detail::NextPage => return false,
            Detail::Full => c,
        };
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

pub(super) enum Detail {
    Full,
    Summary,
    NextPage,
}

impl ChangesOptions {
    /// A commit too large even for an empty page costs no detail rows.
    /// A commit that fits alone but not here starts the next page.
    pub(super) fn detail(&self, listed: u64, rows: u64) -> Detail {
        if self.max_quads > 0 && rows > self.max_quads {
            Detail::Summary
        } else if self.max_quads > 0 && rows > self.max_quads.saturating_sub(listed) {
            Detail::NextPage
        } else {
            Detail::Full
        }
    }

    pub(super) fn check(&self) -> Result<()> {
        self.diff_options(0).check()
    }

    fn diff_options(&self, max_quads: u64) -> DiffOptions {
        self.diff_options_in(max_quads, None)
    }

    fn diff_options_in(&self, max_quads: u64, graph: Option<&GraphName>) -> DiffOptions {
        DiffOptions {
            graph: graph.cloned(),
            max_quads,
            cancel: self.cancel.clone(),
            cancellation: None,
            deadline: self.deadline,
            graphs: self.graphs.clone(),
            terms: None,
        }
    }
}

/// Options with the further cancellation sources of a caller inside the engine, which
/// [`ChangesOptions`] has no field for.
pub(super) struct Controlled<'o> {
    pub(super) options: &'o ChangesOptions,
    pub(super) cancellation: Option<&'o crate::task::Cancellation>,
}

impl Controlled<'_> {
    pub(super) fn check(&self) -> Result<()> {
        self.diff_options(0).check()
    }

    fn diff_options(&self, max_quads: u64) -> DiffOptions {
        self.diff_options_in(max_quads, None)
    }

    fn diff_options_in(&self, max_quads: u64, graph: Option<&GraphName>) -> DiffOptions {
        DiffOptions {
            cancellation: self.cancellation.cloned(),
            ..self.options.diff_options_in(max_quads, graph)
        }
    }

    /// The controls for waits and reads under the store's own locks.
    pub(super) fn write_options(&self) -> crate::guard::WriteOptions {
        crate::guard::WriteOptions {
            cancel: self.options.cancel.clone(),
            cancellation: self.cancellation.cloned(),
            deadline: self.options.deadline,
            ..Default::default()
        }
    }
}

impl Store {
    /// Refuse callers whose triple protections depend on the data state (classes or
    /// patterns) rather than raw quad deltas alone.
    pub(super) fn check_change_feed_triple_admission(o: &ChangesOptions) -> Result<()> {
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
        Ok(())
    }

    /// Check support-aware projection visibility admission AFTER the caller has captured
    /// its upper commit bound (`head`).
    ///
    /// Because `enable_managed` publishes `OwnerKind::Evidence` strictly before any
    /// accepted projection commit can advance the store head, bounding the upper commit
    /// before calling this check guarantees either that the bound predates any evidence
    /// projection or that the subsequent Acquire load below observes `OwnerKind::Evidence`
    /// and refuses.
    pub(super) fn check_change_feed_evidence_admission(&self, o: &ChangesOptions) -> Result<()> {
        #[cfg(test)]
        changes_admission_tests::observe(changes_admission_tests::Phase::BeforeAdmission);
        if o.graphs
            .as_ref()
            .is_some_and(|a| self.has_evidence_visibility_for_access(a))
        {
            return Err(Error::NotPermitted(
                "the change feed is not available to a caller whose view is subject to \
                 support-aware projection visibility; the diff between two commits is"
                    .into(),
            ));
        }
        #[cfg(test)]
        changes_admission_tests::observe(changes_admission_tests::Phase::AfterAdmission);
        Ok(())
    }

    /// Whether the change feed serves a caller with the view `access`, or the refusal
    /// [`changes`](Self::changes) answers. A reader that applies the view to
    /// [`commit_deltas`](Self::commit_deltas) itself asks after it has read a page, so
    /// that a page read before the feed began to refuse the view is not used after it.
    pub fn change_feed_admits(&self, access: &Arc<crate::access::GraphAccess>) -> Result<()> {
        let o = ChangesOptions {
            graphs: Some(access.clone()),
            ..Default::default()
        };
        Self::check_change_feed_triple_admission(&o)?;
        self.check_change_feed_evidence_admission(&o)
    }

    /// The commits after commit `after`, each with its net changes, in order: a page of
    /// at most `o.max_commits` commits (none when `after` is the head). `after` must be
    /// readable, like every commit listed: a commit past the head is
    /// [`Error::NotFound`]. The commits the write-ahead logs no longer hold are read
    /// from the change log, and a commit neither has is [`Error::HistoryGone`]. A page
    /// ends early where one source does, so the next page reads from the other or
    /// reports the commit that cannot be read.
    pub fn changes(&self, after: u64, o: &ChangesOptions) -> Result<ChangePage> {
        self.changes_controlled(
            after,
            &Controlled {
                options: o,
                cancellation: None,
            },
        )
    }

    /// [`changes`](Self::changes) that also ends with the sources of `controlled`.
    pub(super) fn changes_controlled(
        &self,
        after: u64,
        controlled: &Controlled<'_>,
    ) -> Result<ChangePage> {
        let o = controlled.options;
        Self::check_change_feed_triple_admission(o)?;
        // Bound the upper commit BEFORE checking family evidence admission so raw log
        // reads remain bounded to commits <= `head.seq` if Evidence enables concurrently.
        let wo = controlled.write_options();
        let head = self.head_commit_until(&wo)?;
        self.failpoint("changes-after-head");
        self.check_change_feed_evidence_admission(o)?;
        if after > head.seq {
            return Err(Error::NotFound(format!(
                "no commit {after} (head is {})",
                head.seq
            )));
        }
        self.changes_in(after, controlled, head, &wo, None)
    }

    /// The changes of the commits after `after` in one graph: a page of at most
    /// `o.max_commits` commits that touch `graph`, in order. The commits between them
    /// are left out, and [`ChangePage::next`] counts them, so a page can be empty and
    /// still move the cursor. A page reads at most 65,536 commits.
    ///
    /// The change log's index names the commits that touch the graph, so the records of
    /// the others are not read. Commits that the log does not record are read as
    /// [`Store::changes`] reads them, and one whose changes nothing holds any more is
    /// listed without them, whether or not it touched the graph
    /// ([`CommitChanges::counts_whole_commit`]).
    ///
    /// A graph that the caller may not read has no commits, as one that does not exist.
    pub fn graph_changes(
        &self,
        after: u64,
        graph: &GraphName,
        o: &ChangesOptions,
    ) -> Result<ChangePage> {
        Self::check_change_feed_triple_admission(o)?;
        let wo = crate::guard::WriteOptions {
            cancel: o.cancel.clone(),
            deadline: o.deadline,
            ..Default::default()
        };
        // bounded before the evidence admission, as in `changes`
        let head = self.head_commit_until(&wo)?;
        self.check_change_feed_evidence_admission(o)?;
        if after > head.seq {
            return Err(Error::NotFound(format!(
                "no commit {after} (head is {})",
                head.seq
            )));
        }
        let last = head.seq.min(after.saturating_add(GRAPH_COMMITS));
        let log = self.changelog.as_ref().filter(|l| l.is_enabled());
        if let Some(log) = log {
            log.flush_until(false, &wo)?;
        }
        let mut page = Page::of_graph(o);
        let mut read = after;
        while read < last && !page.full() {
            o.check()?;
            // the commits up to `recorded` are in the log, and those up to `hole` are not
            let (recorded, hole) = match log {
                None => (read, last),
                Some(log) => {
                    let holes = log.unrecorded_in_checked(read + 1, last, &mut || o.check())?;
                    match holes.iter().min_by_key(|h| h.from) {
                        None => (last, last),
                        Some(h) => (h.from - 1, h.to),
                    }
                }
            };
            if let Some(log) = log
                && read < recorded
            {
                match self.graph_page_from_log(log, &mut page, read, recorded, graph, &wo)? {
                    Some(through) => read = through,
                    // retention dropped records: look again
                    None => continue,
                }
                if read < recorded {
                    break;
                }
                continue;
            }
            let some = ChangesOptions {
                max_commits: usize::try_from(hole - read)
                    .unwrap_or(usize::MAX)
                    .min(1_000),
                ..o.clone()
            };
            let some = Controlled {
                options: &some,
                cancellation: None,
            };
            let part = match self.changes_in(read, &some, head, &wo, Some(graph)) {
                Ok(part) => part,
                Err(e @ (Error::Cancelled | Error::Timeout)) => return Err(e),
                // what was read is an answer, and the next page reports the error
                Err(_) if read > after => break,
                Err(e) => return Err(e),
            };
            let end = part.next();
            if end == read {
                break;
            }
            let mut stopped = false;
            for c in part.commits {
                let seq = c.commit.seq;
                if c.complete() && c.len() == 0 {
                    continue;
                }
                if !page.push(c) {
                    read = seq - 1;
                    stopped = true;
                    break;
                }
            }
            if stopped {
                break;
            }
            read = end;
        }
        let mut page = ChangePage::new(after, head, page.commits);
        page.read = read;
        Ok(page)
    }

    /// Add the commits `after + 1..=through` that touch `graph` to `page`, all of which
    /// the log records. Returns the last commit read, which is before `through` when the
    /// page is full, and `None`, with nothing added, when the log no longer records them.
    fn graph_page_from_log(
        &self,
        log: &ChangeLog,
        page: &mut Page<'_>,
        after: u64,
        through: u64,
        graph: &GraphName,
        wo: &crate::guard::WriteOptions,
    ) -> Result<Option<u64>> {
        /// The changes of one commit in the graph.
        struct Open {
            commit: Arc<ChangeCommit>,
            changes: Vec<(QuadKey, bool)>,
            added: u64,
            total: u64,
        }
        let o = page.o;
        let filter = LogFilter {
            keys: [Some(vec![graph_key(graph)]), None, None, None],
        };
        let view = o.graphs.as_ref().filter(|a| !a.reads_everything());
        let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
        let before = (page.commits.len(), page.listed);
        let close = |page: &mut Page<'_>, open: Open| -> Result<bool> {
            let commit = self
                .commit_until(open.commit.seq, wo)?
                .unwrap_or_else(|| open.commit.info());
            let c = if o.max_quads > 0 && open.total > o.max_quads {
                CommitChanges {
                    commit,
                    added: open.added,
                    removed: open.total - open.added,
                    changes: None,
                    whole: false,
                }
            } else {
                CommitChanges::from_net(commit, open.changes.into_iter().collect())
            };
            Ok(page.push(c))
        };
        let mut open: Option<Open> = None;
        let mut stopped: Option<u64> = None;
        let holes = log.scan_with_control(
            after + 1,
            through,
            &filter,
            false,
            true,
            false,
            Some(wo),
            None,
            &mut || o.check(),
            None,
            &mut |c, added, k: &QuadKey| {
                if view.is_some_and(|a| !super::diff::visible_key(a, &mut readable, k)) {
                    return Ok(true);
                }
                if open.as_ref().is_some_and(|p| p.commit.seq != c.seq)
                    && let Some(done) = open.take()
                {
                    let seq = done.commit.seq;
                    if !close(page, done)? {
                        stopped = Some(seq - 1);
                        return Ok(false);
                    }
                    if page.full() {
                        stopped = Some(c.seq - 1);
                        return Ok(false);
                    }
                }
                let p = open.get_or_insert_with(|| Open {
                    commit: c.clone(),
                    changes: Vec::new(),
                    added: 0,
                    total: 0,
                });
                p.total += 1;
                p.added += u64::from(added);
                if o.max_quads > 0 && p.total > o.max_quads {
                    p.changes = Vec::new();
                } else {
                    p.changes.push((k.clone(), added));
                }
                Ok(true)
            },
        )?;
        if !holes.is_empty() {
            page.commits.truncate(before.0);
            page.listed = before.1;
            return Ok(None);
        }
        if stopped.is_none()
            && let Some(done) = open.take()
        {
            let seq = done.commit.seq;
            if !close(page, done)? {
                stopped = Some(seq - 1);
            }
        }
        Ok(Some(stopped.unwrap_or(through)))
    }

    /// [`Store::changes`] once its caller is admitted, with the changes of `graph` alone
    /// when it is given. Every commit is listed, those that do not touch the graph
    /// without changes.
    fn changes_in(
        &self,
        after: u64,
        controlled: &Controlled<'_>,
        head: CommitInfo,
        wo: &crate::guard::WriteOptions,
        graph: Option<&GraphName>,
    ) -> Result<ChangePage> {
        let o = controlled.options;
        let scope = graph.map(graph_key);
        let outside = |k: &QuadKey| scope.as_ref().is_some_and(|g| k[0][..] != g[..]);
        let mut page = match graph {
            Some(_) => Page::of_graph(o),
            None => Page::new(o),
        };
        let last = head
            .seq
            .min(after.saturating_add(o.max_commits.max(1) as u64));
        if after == head.seq {
            return Ok(ChangePage::new(after, head, Vec::new()));
        }
        let meta = |seq: u64| {
            self.commit_until(seq, wo)?
                .ok_or_else(|| Error::NotFound(format!("commit {seq} is not in the catalog")))
        };
        let Some(hist) = &self.history else {
            // in-memory: the kept states, commit by commit
            for s in after + 1..=last {
                let d = match self.diff(
                    &At::Commit(s - 1),
                    &At::Commit(s),
                    &controlled.diff_options_in(0, graph),
                ) {
                    Ok(d) => d,
                    Err(e @ (Error::Cancelled | Error::Timeout)) => return Err(e),
                    Err(e) if page.commits.is_empty() => {
                        return match self.changes_from_log(after, last, head, controlled, graph)? {
                            Some(p) => Ok(p),
                            None => Err(e),
                        };
                    }
                    Err(_) => break,
                };
                let c = CommitChanges::from_diff(d);
                if !page.push(c) {
                    break;
                }
            }
            return Ok(ChangePage::new(after, head, page.commits));
        };
        // the page stays within one atomically planned and opened readable range
        let steps = match self.plan_and_open_changes_until(after, last, wo)? {
            Ok((_planned_last, steps)) => steps,
            Err(seq) => {
                // the write-ahead logs no longer hold the next commit: the change log may
                if let Some(p) = self.changes_from_log(after, last, head, controlled, graph)? {
                    return Ok(p);
                }
                let info = self.commit_until(seq, wo)?;
                let h = crate::budgeted::Control::lock(wo, hist)?;
                return Err(self.history_gone(&h, seq, head.seq, None, info));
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
                            let ddo = controlled.diff_options(0);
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
                                if outside(&k)
                                    || view.is_some_and(|a| {
                                        !super::diff::visible_key(a, &mut readable, &k)
                                    })
                                {
                                    continue;
                                }
                                net.insert(k, added);
                            }
                            if !page.push(CommitChanges::from_net(meta(seq)?, net)) {
                                return Ok(ChangePage::new(after, head, page.commits));
                            }
                        }
                        if seq >= through {
                            break;
                        }
                    }
                }
                OpenedStep::Compare { a, b } => {
                    // a single bulk commit (b == a + 1): compare its two states
                    let c = match self.bulk_commit_changes(meta(b)?, controlled, graph) {
                        Err(Error::BudgetExceeded(_)) => CommitChanges::counts_only(meta(b)?),
                        c => c?,
                    };
                    debug_assert_eq!(a + 1, b);
                    if !page.push(c) {
                        break;
                    }
                }
            }
            if page.full() {
                break;
            }
        }
        Ok(ChangePage::new(after, head, page.commits))
    }

    /// The changes of a commit that no log records, from the states before and after it.
    /// The changes of one graph are counted exactly when they pass the page's limit, and
    /// those of a whole commit, whose counts the commit itself holds, end in
    /// [`Error::BudgetExceeded`].
    fn bulk_commit_changes(
        &self,
        commit: CommitInfo,
        controlled: &Controlled<'_>,
        graph: Option<&GraphName>,
    ) -> Result<CommitChanges> {
        let max = controlled.options.max_quads;
        let seq = commit.seq;
        if graph.is_some() {
            let counted =
                self.count_commit_changes(seq, max, &controlled.diff_options_in(0, graph))?;
            return Ok(CommitChanges::from_counted(commit, counted));
        }
        self.diff(
            &At::Commit(seq - 1),
            &At::Commit(seq),
            &controlled.diff_options(max),
        )
        .map(CommitChanges::from_diff)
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
        Self::check_change_feed_triple_admission(o)?;
        o.check()?;
        let wo = crate::guard::WriteOptions {
            cancel: o.cancel.clone(),
            deadline: o.deadline,
            ..Default::default()
        };
        let mut page = Page::new(o);
        let meta = |seq: u64| {
            self.commit_until(seq, &wo)?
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
                let c = CommitChanges::from_diff(d);
                if !page.push_replay(c, allow_summary)? {
                    break;
                }
            }
            return Ok(page.commits);
        };
        let steps = match self.plan_and_open_changes_until(after, last, &wo)? {
            Ok((_planned_last, steps)) => steps,
            Err(seq) => {
                let head = self.snapshot().commit;
                let info = self.commit_until(seq, &wo)?;
                let h = crate::budgeted::Control::lock(&wo, hist)?;
                return Err(self.history_gone(&h, seq, head, None, info));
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
                        Ok(d) => CommitChanges::from_diff(d),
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
        Self::check_change_feed_triple_admission(o)?;
        o.check()?;
        let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) else {
            return Ok(None);
        };
        let wo = crate::guard::WriteOptions {
            cancel: o.cancel.clone(),
            deadline: o.deadline,
            ..Default::default()
        };
        log.flush_until(false, &wo)?;
        let mut page = Page::new(o);
        let view = o.graphs.as_ref().filter(|a| !a.reads_everything());
        let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
        let ddo = o.diff_options(0);
        let meta = |c: &ChangeCommit| -> Result<CommitInfo> {
            Ok(self.commit_until(c.seq, &wo)?.unwrap_or_else(|| c.info()))
        };
        let mut next = after + 1;
        while next <= last && !page.full() {
            let mut summary: Option<Arc<ChangeCommit>> = None;
            log.commits_until(next, last, &wo, &mut || ddo.check(), &mut |e| match e {
                LogCommit::Changes(c, changes) => {
                    let mut net: FxHashMap<QuadKey, bool> = FxHashMap::default();
                    for (add, k) in changes {
                        if view.is_some_and(|a| !super::diff::visible_key(a, &mut readable, &k)) {
                            continue;
                        }
                        net.insert(k, add);
                    }
                    if !page.push_replay(CommitChanges::from_net(meta(&c)?, net), allow_summary)? {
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
            // Never silently fall back to retained states (`self.diff`) inside a
            // ChangeLog-sourced replay page: keep stored summaries strictly as
            // counts-only records when allowed, or stop/refuse when disallowed.
            if !allow_summary {
                if !page.commits.is_empty() {
                    break;
                }
                return Ok(None);
            }
            if !page.push_replay(CommitChanges::counts_only(meta(&c)?), allow_summary)? {
                break;
            }
            next = c.seq + 1;
        }
        if page.commits.is_empty() {
            return Ok(None);
        }
        Ok(Some(page.commits))
    }

    /// What decides which commits [`changes`](Self::changes) can read now (see
    /// [`ChangesReadable`]). The change log is read without a lock, and the history's
    /// lock is waited for briefly: `None` when it stays held.
    pub fn changes_readable(&self) -> Option<ChangesReadable> {
        const WAIT: std::time::Duration = std::time::Duration::from_millis(2);
        let head = self.snapshot();
        let mut ranges = if let Some(hist) = &self.history {
            let current = crate::commit::generation_number(&head.generation.name);
            hist.try_lock_for(WAIT)?
                .reconstructable(current, head.commit)
        } else if let Some(mem) = &self.mem_history {
            mem.try_lock_for(WAIT)?.reconstructable(head.commit)
        } else {
            vec![(head.commit, head.commit)]
        };
        ranges.shrink_to_fit();
        let log = self.changelog.as_ref().map(|l| (l.is_enabled(), l.drops()));
        Some(ChangesReadable { ranges, log })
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
        controlled: &Controlled<'_>,
        graph: Option<&GraphName>,
    ) -> Result<Option<ChangePage>> {
        let o = controlled.options;
        let scope = graph.map(graph_key);
        let outside = |k: &QuadKey| scope.as_ref().is_some_and(|g| k[0][..] != g[..]);
        let Some(log) = self.changelog.as_ref().filter(|l| l.is_enabled()) else {
            return Ok(None);
        };
        let wo = controlled.write_options();
        log.flush_until(false, &wo)?;
        let mut page = match graph {
            Some(_) => Page::of_graph(o),
            None => Page::new(o),
        };
        let view = o.graphs.as_ref().filter(|a| !a.reads_everything());
        let mut readable: FxHashMap<Arc<[u8]>, bool> = FxHashMap::default();
        let ddo = controlled.diff_options(0);
        let meta = |c: &ChangeCommit| -> Result<CommitInfo> {
            Ok(self.commit_until(c.seq, &wo)?.unwrap_or_else(|| c.info()))
        };
        let mut next = after + 1;
        while next <= last && !page.full() {
            // a summary is resolved outside the scan, which holds the log's lock
            let mut summary: Option<Arc<ChangeCommit>> = None;
            log.commits_until(next, last, &wo, &mut || ddo.check(), &mut |e| match e {
                LogCommit::Changes(c, changes) => {
                    let mut net: FxHashMap<QuadKey, bool> = FxHashMap::default();
                    for (add, k) in changes {
                        // a graph view lists the changes of its graphs only
                        if outside(&k)
                            || view.is_some_and(|a| !super::diff::visible_key(a, &mut readable, &k))
                        {
                            continue;
                        }
                        net.insert(k, add);
                    }
                    if !page.push(CommitChanges::from_net(meta(&c)?, net)) {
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
            let cc = match self.bulk_commit_changes(meta(&c)?, controlled, graph) {
                Ok(c) => c,
                Err(e @ (Error::Cancelled | Error::Timeout)) => return Err(e),
                Err(_) => CommitChanges::counts_only(meta(&c)?),
            };
            if !page.push(cc) {
                break;
            }
            next = c.seq + 1;
        }
        if page.commits.is_empty() {
            return Ok(None);
        }
        Ok(Some(ChangePage::new(after, head, page.commits)))
    }
}

#[cfg(test)]
mod changes_admission_tests {
    use super::*;
    use crate::access::{GraphAccess, GraphRule, Graphs};
    use crate::managed::{OwnerEntry, OwnerKind};
    use crate::task::Control;
    use oxrdf::{NamedNode, Term};
    use std::cell::RefCell;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Phase {
        BeforeAdmission,
        AfterAdmission,
    }

    type Hook = Box<dyn FnMut(Phase)>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(super) fn observe(phase: Phase) {
        HOOK.with(|h| {
            if let Some(cb) = h.borrow_mut().as_mut() {
                cb(phase);
            }
        });
    }

    struct HookGuard;
    impl Drop for HookGuard {
        fn drop(&mut self) {
            HOOK.with(|h| *h.borrow_mut() = None);
        }
    }

    fn set_hook(cb: impl FnMut(Phase) + 'static) -> HookGuard {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(cb)));
        HookGuard
    }

    fn enable_evidence_and_project(store: &Store, output_iri: &str) {
        use crate::evidence::{ClaimKind, ConflictMode, Policy};
        let settings = crate::evidence::Settings {
            enabled: true,
            source_records: vec!["urn:ev:sources".to_string()],
            proposals: vec!["urn:ev:proposals".to_string()],
            decisions: vec!["urn:ev:decisions".to_string()],
            supports: vec!["urn:ev:supports".to_string()],
            projections: vec![output_iri.to_string()],
            policies: [(
                "main".to_string(),
                Policy {
                    version: 1,
                    admitted_kinds: vec![ClaimKind::Reported],
                    required_scope: Vec::new(),
                    conflicts: ConflictMode::AdmitLabelled,
                    boundary: vec!["urn:ev:sources".to_string(), "urn:ev:proposals".to_string()],
                    decisions: "urn:ev:decisions".to_string(),
                    supports: "urn:ev:supports".to_string(),
                    output: output_iri.to_string(),
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let canonical = settings.canonical(&Control::none()).unwrap();
        let bytes = canonical.bytes().to_vec();
        store
            .enable_managed(
                OwnerKind::Evidence,
                OwnerEntry::for_settings(1, settings.managed_graphs(), &bytes),
                &bytes,
            )
            .unwrap();
        let cap = store
            .managed_writer(OwnerKind::Evidence, uuid::Uuid::new_v4())
            .unwrap();
        let mut txn = store.write();
        txn.set_managed(cap).unwrap();
        let s = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:secret:s")))
            .unwrap();
        let p = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:secret:p")))
            .unwrap();
        let o = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:secret:o")))
            .unwrap();
        let g = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(output_iri)))
            .unwrap();
        txn.insert([s, p, o, g]).unwrap();
        txn.commit().unwrap();
    }

    #[test]
    fn changes_bounds_head_before_evidence_admission() {
        const OUTPUT: &str = "urn:ev:accepted";
        const PUBLIC: &str = "urn:public";
        let access = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new([OUTPUT, PUBLIC], &[])),
            Graphs::none(),
        ));

        // Interleaving A: Evidence is enabled and a projection commits between
        // `head_commit()` and `has_evidence_visibility_for_access()`. Admission MUST refuse.
        let dir_a = tempfile::tempdir().unwrap();
        let store_a = Arc::new(Store::open(dir_a.path(), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &store_a,
            &format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ <urn:a> <urn:p> 1 }} }}"),
            &Default::default(),
        )
        .unwrap();
        {
            let s = store_a.clone();
            let mut fired = false;
            let _g = set_hook(move |phase| {
                if phase == Phase::BeforeAdmission && !fired {
                    fired = true;
                    enable_evidence_and_project(&s, OUTPUT);
                }
            });
            let err = store_a
                .changes(
                    0,
                    &ChangesOptions {
                        graphs: Some(access.clone()),
                        ..Default::default()
                    },
                )
                .err();
            assert!(
                matches!(err, Some(Error::NotPermitted(_))),
                "expected NotPermitted when Evidence enables before admission, got {err:?}"
            );
        }

        // Interleaving B: Evidence is enabled and a projection commits immediately AFTER
        // `has_evidence_visibility_for_access()`. Because `head` was bounded beforehand,
        // the WAL scan MUST stop at pre-enablement head `c1` and never leak the projection.
        let dir_b = tempfile::tempdir().unwrap();
        let store_b = Arc::new(Store::open(dir_b.path(), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &store_b,
            &format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ <urn:b> <urn:p> 1 }} }}"),
            &Default::default(),
        )
        .unwrap();
        let c1 = store_b.head_commit().seq;
        {
            let s = store_b.clone();
            let mut fired = false;
            let _g = set_hook(move |phase| {
                if phase == Phase::AfterAdmission && !fired {
                    fired = true;
                    enable_evidence_and_project(&s, OUTPUT);
                }
            });
            let page = store_b
                .changes(
                    0,
                    &ChangesOptions {
                        graphs: Some(access),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(page.head.seq, c1);
            assert!(
                store_b.head_commit().seq > c1,
                "post-admission projection commit must have advanced store head"
            );
            for cc in &page.commits {
                assert!(
                    cc.commit.seq <= c1,
                    "bounded change page must not include post-enablement commit {}",
                    cc.commit.seq
                );
                for (_, q) in cc.iter() {
                    assert_ne!(q.subject.to_string(), "<urn:secret:s>");
                }
            }
        }
    }

    #[test]
    fn replay_changes_refuses_evidence_visibility_on_wal_and_changelog() {
        use crate::history::{
            ReplayCursor, ReplayDomain, ReplayPolicy, ReplaySource, RetainedPosition,
        };

        const OUTPUT: &str = "urn:ev:accepted";
        const PUBLIC: &str = "urn:public";
        let access = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new([OUTPUT, PUBLIC], &[])),
            Graphs::none(),
        ));
        let policy = ReplayPolicy::history_feed();

        for (use_changelog, expected_source) in [
            (false, ReplaySource::RetainedGenerations),
            (true, ReplaySource::ChangeLog),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(
                dir.path(),
                StoreOptions {
                    group_commit: false,
                    change_log: use_changelog,
                    ..Default::default()
                },
            )
            .unwrap();
            if let Some(log) = store.change_log() {
                log.set_background(false);
            }
            crate::sparql::update::update(
                &store,
                &format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ <urn:pub> <urn:p> 1 }} }}"),
                &Default::default(),
            )
            .unwrap();
            enable_evidence_and_project(&store, OUTPUT);
            if use_changelog {
                store.flush_change_log().unwrap();
                store.compact().unwrap();
            }

            let cursor0 = ReplayCursor::new(
                ReplayDomain::History,
                RetainedPosition::at_commit(store.position_epoch(None), 0),
            );
            // Unrestricted caller sees the projection commit from the expected source.
            let unrestricted = store
                .replay_changes(&cursor0, &ChangesOptions::default(), &policy, None)
                .unwrap();
            assert_eq!(unrestricted.source, Some(expected_source));
            assert!(
                unrestricted
                    .commits
                    .iter()
                    .flat_map(|c| c.iter())
                    .any(|(_, q)| q.subject.to_string() == "<urn:secret:s>"),
                "unrestricted replay on {expected_source:?} should observe projection commit"
            );

            // Graph-scoped caller subject to support-aware visibility MUST be refused.
            let scoped_opts = ChangesOptions {
                graphs: Some(access.clone()),
                ..Default::default()
            };
            let err = store
                .replay_changes(&cursor0, &scoped_opts, &policy, None)
                .err();
            assert!(
                matches!(err, Some(Error::NotPermitted(_))),
                "expected NotPermitted on {expected_source:?} replay, got {err:?}"
            );

            // Caught-up cursor MUST also refuse rather than returning a page.
            let head_cursor = ReplayCursor::new(
                ReplayDomain::History,
                RetainedPosition::at_commit(store.position_epoch(None), store.head_commit().seq),
            );
            let caught_up_err = store
                .replay_changes(&head_cursor, &scoped_opts, &policy, None)
                .err();
            assert!(
                matches!(caught_up_err, Some(Error::NotPermitted(_))),
                "expected NotPermitted on caught-up {expected_source:?} replay, got {caught_up_err:?}"
            );
        }
    }

    #[test]
    fn replay_changes_bounds_head_before_evidence_admission_on_wal_and_changelog() {
        use crate::history::{
            ReplayCursor, ReplayDomain, ReplayPolicy, ReplaySource, RetainedPosition,
        };

        const OUTPUT: &str = "urn:ev:accepted";
        const PUBLIC: &str = "urn:public";
        let access = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new([OUTPUT, PUBLIC], &[])),
            Graphs::none(),
        ));
        let policy = ReplayPolicy::history_feed();

        for (use_changelog, expected_source) in [
            (false, ReplaySource::RetainedGenerations),
            (true, ReplaySource::ChangeLog),
        ] {
            // Interleaving A: Evidence is enabled and a projection commits between
            // capturing the replay head and `has_evidence_visibility_for_access()`.
            // Admission MUST refuse.
            let dir_a = tempfile::tempdir().unwrap();
            let store_a = Arc::new(
                Store::open(
                    dir_a.path(),
                    StoreOptions {
                        group_commit: false,
                        change_log: use_changelog,
                        ..Default::default()
                    },
                )
                .unwrap(),
            );
            if let Some(log) = store_a.change_log() {
                log.set_background(false);
            }
            crate::sparql::update::update(
                &store_a,
                &format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ <urn:a> <urn:p> 1 }} }}"),
                &Default::default(),
            )
            .unwrap();
            if use_changelog {
                store_a.flush_change_log().unwrap();
                store_a.compact().unwrap();
            }
            let cursor_a = ReplayCursor::new(
                ReplayDomain::History,
                RetainedPosition::at_commit(store_a.position_epoch(None), 0),
            );
            {
                let s = store_a.clone();
                let mut fired = false;
                let _g = set_hook(move |phase| {
                    if phase == Phase::BeforeAdmission && !fired {
                        fired = true;
                        enable_evidence_and_project(&s, OUTPUT);
                        if use_changelog {
                            s.flush_change_log().unwrap();
                            s.compact().unwrap();
                        }
                    }
                });
                let err = store_a
                    .replay_changes(
                        &cursor_a,
                        &ChangesOptions {
                            graphs: Some(access.clone()),
                            ..Default::default()
                        },
                        &policy,
                        None,
                    )
                    .err();
                assert!(
                    matches!(err, Some(Error::NotPermitted(_))),
                    "expected NotPermitted on {expected_source:?} when Evidence enables before admission, got {err:?}"
                );
            }

            // Interleaving B: Evidence is enabled and a projection commits immediately
            // AFTER `has_evidence_visibility_for_access()`. Because the replay head was
            // captured beforehand, BOTH the WAL and change-log readers MUST stop at
            // pre-enablement head `c1` and never leak the projection.
            let dir_b = tempfile::tempdir().unwrap();
            let store_b = Arc::new(
                Store::open(
                    dir_b.path(),
                    StoreOptions {
                        group_commit: false,
                        change_log: use_changelog,
                        ..Default::default()
                    },
                )
                .unwrap(),
            );
            if let Some(log) = store_b.change_log() {
                log.set_background(false);
            }
            crate::sparql::update::update(
                &store_b,
                &format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ <urn:b> <urn:p> 1 }} }}"),
                &Default::default(),
            )
            .unwrap();
            if use_changelog {
                store_b.flush_change_log().unwrap();
                store_b.compact().unwrap();
            }
            let c1 = store_b.head_commit().seq;
            let cursor_b = ReplayCursor::new(
                ReplayDomain::History,
                RetainedPosition::at_commit(store_b.position_epoch(None), 0),
            );
            {
                let s = store_b.clone();
                let mut fired = false;
                let _g = set_hook(move |phase| {
                    if phase == Phase::AfterAdmission && !fired {
                        fired = true;
                        enable_evidence_and_project(&s, OUTPUT);
                        if use_changelog {
                            s.flush_change_log().unwrap();
                            s.compact().unwrap();
                        }
                    }
                });
                let page = store_b
                    .replay_changes(
                        &cursor_b,
                        &ChangesOptions {
                            graphs: Some(access.clone()),
                            ..Default::default()
                        },
                        &policy,
                        None,
                    )
                    .unwrap();
                assert_eq!(page.source, Some(expected_source));
                assert_eq!(page.head_position.commit_seq, c1);
                assert!(
                    store_b.head_commit().seq > c1,
                    "post-admission projection commit must have advanced store head on {expected_source:?}"
                );
                assert!(
                    !page.commits.is_empty(),
                    "pre-enablement commit on {expected_source:?} should still be returned"
                );
                for cc in &page.commits {
                    assert!(
                        cc.commit.seq <= c1,
                        "bounded {expected_source:?} replay page must not include post-enablement commit {}",
                        cc.commit.seq
                    );
                    for (_, q) in cc.iter() {
                        assert_ne!(q.subject.to_string(), "<urn:secret:s>");
                    }
                }
            }
        }
    }
}
