//! The embedding state of a store: per index, the queue of (subject, graph) pairs to
//! reconcile, the pending full pass, the record of what was embedded and the counters
//! of the status. The store's code (`store/embed.rs`) reads and writes it.

use super::client::{self, CallError, Waits};
use super::config::EmbeddingConfig;
use super::{EmbeddingBatch, EmbeddingError, Environment, FailureKind, Fnv};
use crate::id::{Id, Tag};
use crate::store::Snapshot;
use parking_lot::{Condvar, Mutex};
use rustc_hash::FxHashMap;
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A subject or graph by a key that survives compactions: its vocabulary key, or the
/// raw id of an inline term (blank nodes, the default graph).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Node {
    Key(Box<[u8]>),
    Inline(u64),
}

impl Node {
    pub fn of(snap: &Snapshot, id: Id) -> Option<Node> {
        match id.tag() {
            Tag::Vocab | Tag::Delta => snap.key(id).map(|k| Node::Key(k.into())),
            _ => Some(Node::Inline(id.0)),
        }
    }

    /// The id in `snap` (`None`: the term is not in it).
    pub fn id(&self, snap: &Snapshot) -> Option<Id> {
        match self {
            Node::Key(k) => snap.lookup_key(k),
            Node::Inline(r) => Some(Id(*r)),
        }
    }

    fn hash_into(&self, h: &mut Fnv) {
        match self {
            Node::Key(k) => {
                h.write(&[1]);
                h.write(&(k.len() as u64).to_le_bytes());
                h.write(k);
            }
            Node::Inline(r) => {
                h.write(&[2]);
                h.write(&r.to_le_bytes());
            }
        }
    }
}

/// A subject and the graph of its text and vectors.
pub(crate) type Pair = (Node, Node);

/// The record key of a pair.
pub(crate) fn pair_hash(p: &Pair) -> u64 {
    let mut h = Fnv::default();
    p.1.hash_into(&mut h);
    p.0.hash_into(&mut h);
    h.0.max(1)
}

/// The record value of a pair's (sorted, distinct) inputs; never 0, which marks a
/// removed pair.
pub(crate) fn inputs_hash(inputs: &[String]) -> u64 {
    let mut h = Fnv::default();
    h.write(&(inputs.len() as u64).to_le_bytes());
    for i in inputs {
        h.write(&(i.len() as u64).to_le_bytes());
        h.write(i.as_bytes());
    }
    h.0.max(1)
}

const MAGIC: &[u8; 8] = b"SPKEMB1\n";
const HEADER: usize = 16;
const REC: usize = 16;

/// The record of reconciled pairs: pair hash → inputs hash, as of the last
/// reconciliation. A persistent store appends it to `embed/<name>.log`; the file's
/// header holds the provider identity, and a different one starts it over.
pub(crate) struct Record {
    map: FxHashMap<u64, u64>,
    path: Option<PathBuf>,
    out: Option<std::io::BufWriter<std::fs::File>>,
    /// records in the file
    written: u64,
    identity: u64,
}

impl Record {
    pub fn open(dir: Option<&Path>, name: &str, identity: u64) -> Record {
        let mut r = Record {
            map: FxHashMap::default(),
            path: dir.map(|d| d.join(format!("{name}.log"))),
            out: None,
            written: 0,
            identity,
        };
        if let Some(p) = r.path.clone() {
            match std::fs::File::open(&p) {
                Ok(mut f) => {
                    let mut b = Vec::new();
                    if f.read_to_end(&mut b).is_ok()
                        && b.len() >= HEADER
                        && &b[..8] == MAGIC
                        && u64::from_le_bytes(b[8..16].try_into().unwrap()) == identity
                    {
                        for c in b[HEADER..].as_chunks::<REC>().0 {
                            let k = u64::from_le_bytes(c[..8].try_into().unwrap());
                            let v = u64::from_le_bytes(c[8..].try_into().unwrap());
                            if v == 0 {
                                r.map.remove(&k);
                            } else {
                                r.map.insert(k, v);
                            }
                            r.written += 1;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(target: "sparkles::vector::embed::worker", "embedding record {}: {e}", p.display())
                }
            }
            // a damaged or foreign file is written anew
            r.rewrite();
        }
        r
    }

    pub fn get(&self, k: u64) -> Option<u64> {
        self.map.get(&k).copied()
    }

    /// Record a pair (`v == 0`: removed).
    pub fn set(&mut self, k: u64, v: u64) {
        let changed = if v == 0 {
            self.map.remove(&k).is_some()
        } else {
            self.map.insert(k, v) != Some(v)
        };
        if !changed {
            return;
        }
        if let Some(out) = self.out.as_mut() {
            let mut rec = [0u8; REC];
            rec[..8].copy_from_slice(&k.to_le_bytes());
            rec[8..].copy_from_slice(&v.to_le_bytes());
            if let Err(e) = out.write_all(&rec) {
                tracing::warn!(target: "sparkles::vector::embed::worker", "embedding record: {e}");
                self.out = None;
            }
            self.written += 1;
        }
    }

    /// Flush the records written so far, and rewrite the file once it holds more than
    /// twice as many records as pairs.
    pub fn flush(&mut self) {
        if let Some(out) = self.out.as_mut()
            && let Err(e) = out.flush()
        {
            tracing::warn!(target: "sparkles::vector::embed::worker", "embedding record: {e}");
            self.out = None;
        }
        if self.written > 2 * self.map.len() as u64 + 1024 {
            self.rewrite();
        }
    }

    /// Finish buffered output while Store still owns its directory exclusion.
    /// Retained Embedder Arcs must have no output left to flush when they drop.
    fn close_output(&mut self) {
        if let Some(mut out) = self.out.take()
            && let Err(error) = out.flush()
        {
            tracing::warn!(target: "sparkles::vector::embed::worker", "embedding record: {error}");
        }
    }

    /// Forget every pair (`reembed`, a new identity).
    pub fn clear(&mut self, identity: u64) {
        self.map.clear();
        self.identity = identity;
        self.rewrite();
    }

    fn rewrite(&mut self) {
        let Some(p) = self.path.clone() else {
            return;
        };
        self.out = None;
        let write = || -> std::io::Result<std::fs::File> {
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            let tmp = p.with_extension("log.tmp");
            let mut b = Vec::with_capacity(HEADER + self.map.len() * REC);
            b.extend_from_slice(MAGIC);
            b.extend_from_slice(&self.identity.to_le_bytes());
            for (k, v) in &self.map {
                b.extend_from_slice(&k.to_le_bytes());
                b.extend_from_slice(&v.to_le_bytes());
            }
            std::fs::write(&tmp, &b)?;
            std::fs::rename(&tmp, &p)?;
            std::fs::OpenOptions::new().append(true).open(&p)
        };
        match write() {
            Ok(f) => {
                self.out = Some(std::io::BufWriter::new(f));
                self.written = self.map.len() as u64;
            }
            Err(e) => {
                tracing::warn!(target: "sparkles::vector::embed::worker", "embedding record {}: {e}", p.display())
            }
        }
    }

    pub fn remove_file(&mut self) {
        self.out = None;
        if let Some(p) = &self.path {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// A full pass over every pair of an index.
pub(crate) struct Pass {
    /// the oldest commit it reconciles: pairs it schedules count from there
    pub seq: u64,
    /// the newest commit whose changes it must read: its snapshot holds at least this
    pub upto: u64,
    /// not before (passes of query sources are spaced)
    pub not_before: Instant,
    /// the least time between the start of this pass and that of a pass that follows
    /// it: the largest gap any request it covers asked for
    pub gap: Duration,
    /// the pairs to look at, read from `snap` when the pass started
    pub running: Option<RunningPass>,
    /// a pass asked for, while this one runs, for commits its snapshot does not hold;
    /// it starts when this one ends
    pub then: Option<FollowUp>,
}

/// A pass that follows the running one: its oldest and newest commit, its start, and
/// the gap it keeps to the pass after it.
pub(crate) struct FollowUp {
    pub seq: u64,
    pub upto: u64,
    pub not_before: Instant,
    pub gap: Duration,
}

impl Pass {
    pub fn new(seq: u64, upto: u64, not_before: Instant, gap: Duration) -> Pass {
        Pass {
            seq,
            upto,
            not_before,
            gap,
            running: None,
            then: None,
        }
    }

    /// The pass that follows this one when it ends (`None`: none was asked for).
    pub fn next(self) -> Option<Pass> {
        self.then
            .map(|f| Pass::new(f.seq, f.upto, f.not_before, f.gap))
    }

    /// Start over (the running pass failed): the next listing reads a newer snapshot,
    /// which covers the follow-up too.
    pub fn restart(&mut self) {
        self.running = None;
        if let Some(f) = self.then.take() {
            self.seq = self.seq.min(f.seq);
            self.upto = self.upto.max(f.upto);
            self.not_before = self.not_before.min(f.not_before);
            self.gap = self.gap.max(f.gap);
        }
    }

    /// Ask for a pass that follows this one, for commits `oldest` to `upto`, not before
    /// `not_before` and `gap` before the pass after it.
    pub fn follow(&mut self, oldest: u64, upto: u64, not_before: Instant, gap: Duration) {
        match &mut self.then {
            Some(f) => {
                f.seq = f.seq.min(oldest);
                f.upto = f.upto.max(upto);
                f.not_before = f.not_before.min(not_before);
                f.gap = f.gap.max(gap);
            }
            None => {
                self.then = Some(FollowUp {
                    seq: oldest,
                    upto,
                    not_before,
                    gap,
                })
            }
        }
    }

    /// The oldest commit it or its follow-up reconciles.
    pub fn oldest(&self) -> u64 {
        self.then.as_ref().map_or(self.seq, |f| f.seq.min(self.seq))
    }
}

pub(crate) struct RunningPass {
    pub snap: Arc<Snapshot>,
    pub pairs: Vec<(u64, u64)>,
    pub pos: usize,
    /// what a query source gave each pair, summarized when the pass listed its pairs,
    /// so that a pass held back by its output or a backoff keeps no texts
    pub query_inputs: Option<FxHashMap<(u64, u64), InputsSummary>>,
}

/// The inputs of a pair, summarized: their hash (0 without inputs) and how many there
/// are.
pub(crate) type InputsSummary = (u64, usize);

/// The summary of `inputs`.
pub(crate) fn summarize(inputs: &[String]) -> InputsSummary {
    let h = if inputs.is_empty() {
        0
    } else {
        inputs_hash(inputs)
    };
    (h, inputs.len())
}

/// The commits that dirtied a queued pair, and who queued it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Dirty {
    pub oldest: u64,
    pub newest: u64,
    /// a commit queued it, so it counts toward the backlog limit of a query source; a
    /// pair only a full pass queued does not
    pub commit: bool,
}

impl Dirty {
    /// Dirtied by commit `seq`.
    pub fn commit(seq: u64) -> Dirty {
        Dirty {
            oldest: seq,
            newest: seq,
            commit: true,
        }
    }

    /// Scheduled by a full pass that reconciles commit `seq`.
    pub fn pass(seq: u64) -> Dirty {
        Dirty {
            oldest: seq,
            newest: seq,
            commit: false,
        }
    }
}

/// The counters of the status.
#[derive(Default)]
pub(crate) struct Stats {
    pub embedded: u64,
    pub requests: u64,
    pub failed: u64,
    /// inputs sent to the provider
    pub inputs: u64,
    /// failures by kind ([`FailureKind::ALL`]'s order), for the metrics
    pub failures: [u64; FailureKind::ALL.len()],
    pub last_error: Option<EmbeddingError>,
    pub last_batch: Option<EmbeddingBatch>,
}

impl Stats {
    /// Count `n` failures of `kind`.
    pub fn fail(&mut self, kind: FailureKind, n: u64) {
        self.failures[kind as usize] += n;
    }
}

/// The embedding state of one index.
pub(crate) struct Work {
    pub name: String,
    pub emb: EmbeddingConfig,
    pub predicate: String,
    pub dimension: usize,
    /// +1 whenever the configuration is replaced: a batch of another epoch is dropped
    pub epoch: u64,
    /// the pairs to reconcile, in the order they were scheduled
    queue: VecDeque<Pair>,
    /// the commits that dirtied each queued pair
    queued: FxHashMap<Pair, Dirty>,
    /// how many queued pairs have each commit as their oldest
    oldest: BTreeMap<u64, usize>,
    /// how many queued pairs a commit queued ([`Dirty::commit`])
    by_commits: usize,
    /// the seq of the oldest pair of the batch out, if one is
    pub in_flight: Option<u64>,
    pub pass: Option<Pass>,
    pub last_pass: Option<Instant>,
    pub record: Record,
    /// pairs that failed for good, with the inputs that failed: skipped until those
    /// change or a full pass runs
    pub failed: FxHashMap<u64, u64>,
    pub stats: Stats,
    pub retry_at: Option<(Instant, i64)>,
    pub next_request: Option<Instant>,
    /// what the query of a query source reads (`None`: a predicate source, or a query
    /// whose footprint cannot be proven)
    pub query_scope: Option<super::scope::QueryScope>,
    /// Whether the inputs of one subject of a query source may be read with `?s` bound
    /// to it. The engine substitutes a bound variable into the query, which keeps its
    /// meaning only when the scope proves it subject-local: in another query it can
    /// remove the variable a `MINUS` shares, or reach into a subquery that does not
    /// select `?s`.
    pub subject_local: bool,
    /// the newest commit that can have changed the inputs of a pair: a batch prepared
    /// at it or later reads them again only after a newer one
    pub inputs_seq: u64,
}

impl Work {
    pub fn new(
        name: &str,
        predicate: &str,
        dimension: usize,
        emb: EmbeddingConfig,
        dir: Option<&Path>,
        epoch: u64,
        seq: u64,
    ) -> Work {
        let identity = emb.identity(dimension);
        let query_scope = emb.query.as_deref().and_then(super::scope::QueryScope::of);
        let subject_local = query_scope.as_ref().is_some_and(|q| q.local.is_some());
        Work {
            name: name.into(),
            predicate: predicate.into(),
            dimension,
            record: Record::open(dir, name, identity),
            emb,
            epoch,
            queue: VecDeque::new(),
            queued: FxHashMap::default(),
            oldest: BTreeMap::new(),
            by_commits: 0,
            in_flight: None,
            pass: Some(Pass::new(seq, seq, Instant::now(), Duration::ZERO)),
            last_pass: None,
            failed: FxHashMap::default(),
            stats: Stats::default(),
            retry_at: None,
            next_request: None,
            query_scope,
            subject_local,
            inputs_seq: seq,
        }
    }

    /// Schedule a pair at the back of the queue, dirtied by commit `seq`.
    pub fn push(&mut self, p: Pair, seq: u64) {
        self.push_back(p, Dirty::commit(seq));
    }

    /// Schedule a pair at the back of the queue for a full pass that reconciles commit
    /// `seq`.
    pub fn push_pass(&mut self, p: Pair, seq: u64) {
        self.push_back(p, Dirty::pass(seq));
    }

    /// Schedule a pair at the back of the queue.
    pub fn push_back(&mut self, p: Pair, d: Dirty) {
        if self.note(&p, d) {
            self.queue.push_back(p);
        }
    }

    /// Schedule a pair at the front of the queue (a batch that goes back).
    pub fn push_front(&mut self, p: Pair, d: Dirty) {
        if self.note(&p, d) {
            self.queue.push_front(p);
        }
    }

    /// Record that `d` dirtied `p`; `true` when `p` was not queued. A pair queued
    /// already keeps the oldest of its commits, so that [`Work::applied`] waits for it.
    fn note(&mut self, p: &Pair, d: Dirty) -> bool {
        match self.queued.get_mut(p) {
            Some(e) => {
                e.newest = e.newest.max(d.newest);
                if d.oldest < e.oldest {
                    let old = std::mem::replace(&mut e.oldest, d.oldest);
                    forget(&mut self.oldest, old);
                    *self.oldest.entry(d.oldest).or_default() += 1;
                }
                if d.commit && !e.commit {
                    e.commit = true;
                    self.by_commits += 1;
                }
                false
            }
            None => {
                self.queued.insert(p.clone(), d);
                *self.oldest.entry(d.oldest).or_default() += 1;
                self.by_commits += usize::from(d.commit);
                true
            }
        }
    }

    /// Unqueue the entry `d` of a pair.
    fn unnote(oldest: &mut BTreeMap<u64, usize>, by_commits: &mut usize, d: Dirty) {
        forget(oldest, d.oldest);
        *by_commits -= usize::from(d.commit);
    }

    /// Take up to `n` pairs from the front of the queue, each with its commits.
    pub fn take(&mut self, n: usize) -> Vec<(Pair, Dirty)> {
        let n = n.min(self.queue.len());
        let mut out = Vec::with_capacity(n);
        for p in self.queue.drain(..n) {
            let d = self.queued.remove(&p).expect("queued");
            Work::unnote(&mut self.oldest, &mut self.by_commits, d);
            out.push((p, d));
        }
        out
    }

    /// Drop the queued pairs that no commit after `seq` dirtied: a full pass that reads
    /// the state of `seq` looks at each of them. Returns the oldest commit of those
    /// dropped, which the pass takes over.
    pub fn drop_covered(&mut self, seq: u64) -> Option<u64> {
        self.drop_where(|d| d.newest <= seq).map(|(o, _)| o)
    }

    /// Drop the queued pairs whose entry matches `f`; the oldest and the newest commit
    /// of those dropped.
    fn drop_where(&mut self, f: impl Fn(&Dirty) -> bool) -> Option<(u64, u64)> {
        let (queued, oldest, by_commits) =
            (&mut self.queued, &mut self.oldest, &mut self.by_commits);
        let mut span: Option<(u64, u64)> = None;
        self.queue.retain(|p| {
            let d = queued[p];
            if !f(&d) {
                return true;
            }
            queued.remove(p);
            Work::unnote(oldest, by_commits, d);
            span = Some(span.map_or((d.oldest, d.newest), |(o, n)| {
                (o.min(d.oldest), n.max(d.newest))
            }));
            false
        });
        span
    }

    /// The queued pairs, in order, each with its oldest commit.
    #[cfg(test)]
    pub fn queued(&self) -> impl Iterator<Item = (&Pair, u64)> {
        self.queue.iter().map(|p| (p, self.queued[p].oldest))
    }

    /// Whether a commit queued `p`.
    pub fn queued_by_commit(&self, p: &Pair) -> bool {
        self.queued.get(p).is_some_and(|d| d.commit)
    }

    /// The pairs queued.
    pub fn backlog(&self) -> usize {
        self.queue.len()
    }

    /// The pairs a commit queued: what the backlog limit of a query source counts.
    pub fn commit_backlog(&self) -> usize {
        self.by_commits
    }

    /// The pairs only a full pass queued.
    pub fn pass_backlog(&self) -> usize {
        self.queue.len() - self.by_commits
    }

    /// The oldest commit of a queued pair.
    pub fn oldest_queued(&self) -> Option<u64> {
        self.oldest.keys().next().copied()
    }

    /// Replace the pairs commits queued with a full pass for their commits and for the
    /// commits `oldest` to `newest`. The pairs a full pass queued stay: the pass they
    /// came from may still run, and dropping them would start it over.
    pub fn promote(&mut self, oldest: u64, newest: u64, gap: Duration) {
        let (o, n) = self
            .drop_where(|d| d.commit)
            .map_or((oldest, newest), |(o, n)| (o.min(oldest), n.max(newest)));
        if self.pass.as_ref().is_some_and(|p| p.running.is_some()) {
            // a running pass may have looked at a dropped pair already, even one whose
            // commits its snapshot holds (a batch that came back): a pass follows it
            let not_before = self.not_before(gap);
            if let Some(p) = &mut self.pass {
                p.follow(o, n, not_before, gap);
            }
        } else {
            self.schedule_pass(o, n, gap);
        }
    }

    /// Put a batch that failed back at the front of the queue, in its order. When the
    /// pairs commits queued would then pass `cap` (a query source's backlog limit), a
    /// full pass replaces them and the batch instead; `true` then.
    pub fn requeue(&mut self, back: Vec<(Pair, Dirty)>, cap: Option<usize>, gap: Duration) -> bool {
        if let Some(cap) = cap {
            let fresh = back
                .iter()
                .filter(|(p, d)| d.commit && !self.queued_by_commit(p))
                .count();
            if self.by_commits + fresh > cap {
                let oldest = back.iter().map(|(_, d)| d.oldest).min();
                let newest = back.iter().map(|(_, d)| d.newest).max();
                if let (Some(o), Some(n)) = (oldest, newest) {
                    self.promote(o, n, gap);
                    return true;
                }
            }
        }
        for (p, d) in back.into_iter().rev() {
            self.push_front(p, d);
        }
        false
    }

    /// Schedule a full pass that reconciles commits `oldest` to `upto` (spaced by `gap`
    /// from the last one).
    pub fn schedule_pass(&mut self, oldest: u64, upto: u64, gap: Duration) {
        let not_before = self.not_before(gap);
        match &mut self.pass {
            None => self.pass = Some(Pass::new(oldest, upto, not_before, gap)),
            // a pass that has not listed its pairs yet covers these commits too; one
            // that lists them meanwhile from an older snapshot leaves a follow-up, which
            // keeps the gap asked for here
            Some(p) if p.running.is_none() => {
                p.seq = p.seq.min(oldest);
                p.upto = p.upto.max(upto);
                p.not_before = p.not_before.min(not_before);
                p.gap = p.gap.max(gap);
            }
            Some(p) => {
                let read = p.running.as_ref().map_or(0, |r| r.snap.commit);
                if upto <= read {
                    // the running pass reads these commits for every pair it lists
                    p.seq = p.seq.min(oldest);
                } else {
                    // it read an older state: another pass follows it, and the running
                    // one goes on, so that commits during a long pass do not restart it
                    p.follow(oldest, upto, not_before, gap);
                }
            }
        }
    }

    /// When a pass asked for now may start: `gap` after the last one.
    fn not_before(&self, gap: Duration) -> Instant {
        let now = Instant::now();
        self.last_pass.map_or(now, |t| (t + gap).max(now))
    }

    /// The oldest commit with work outstanding: queued, in flight or in a pass.
    pub fn oldest_pending(&self) -> Option<u64> {
        [
            self.oldest_queued(),
            self.in_flight,
            self.pass.as_ref().map(Pass::oldest),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// The newest commit whose pairs are all reconciled.
    pub fn applied(&self, head: u64) -> u64 {
        self.oldest_pending()
            .map_or(head, |s| s.saturating_sub(1).min(head))
    }

    /// Record that `what` failed with `e` in the store. The status keeps the text of an
    /// error that a caller can act on, and only the log holds that of any other.
    pub fn store_error(&mut self, kind: FailureKind, what: &str, e: &crate::Error) {
        self.error(kind, format!("{what}: {}", e.public_message()), None);
    }

    /// Record a failure. `message` is shown to callers, so it holds no private cause.
    pub fn error(&mut self, kind: FailureKind, message: String, subject: Option<String>) {
        tracing::warn!(target: "sparkles::embed", "vector index {}: {message}", self.name);
        self.stats.last_error = Some(EmbeddingError {
            at: crate::commit::rfc3339_ms(crate::commit::now_ms()),
            code: kind.name().into(),
            message,
            subject,
        });
    }
}

/// Count one queued pair less whose oldest commit is `seq`.
fn forget(oldest: &mut BTreeMap<u64, usize>, seq: u64) {
    if let Some(n) = oldest.get_mut(&seq) {
        *n -= 1;
        if *n == 0 {
            oldest.remove(&seq);
        }
    }
}

/// An embedding environment that several stores read, if one is set.
pub(crate) type EnvironmentSlot = Arc<parking_lot::RwLock<Option<Arc<Environment>>>>;

/// The embedding state of a store, shared with its worker thread.
#[derive(Default)]
pub struct Embedder {
    pub(crate) works: Mutex<std::collections::BTreeMap<String, Work>>,
    cv: Condvar,
    /// guards the condition variable's waits
    signal: Mutex<bool>,
    closed: AtomicBool,
    /// worker threads running
    attached: AtomicUsize,
    /// overrides the dataset's environment
    pub(crate) env: parking_lot::RwLock<Option<Arc<Environment>>>,
    /// overrides the process's environment for the dataset and its branches
    dataset_env: EnvironmentSlot,
    /// vectors of inputs and query texts by (identity, input)
    pub(crate) cache: QueryCache,
    /// round robin over the indexes
    pub(crate) next: AtomicUsize,
    /// a worker thread was started for this store (by the server)
    pub(crate) spawned: AtomicBool,
}

/// Recently embedded inputs: (identity, input) → vector.
pub(crate) struct QueryCache(quick_cache::sync::Cache<(u64, String), Arc<[f32]>>);

impl Default for QueryCache {
    fn default() -> QueryCache {
        QueryCache(quick_cache::sync::Cache::new(4096))
    }
}

impl QueryCache {
    pub fn get(&self, identity: u64, input: &str) -> Option<Arc<[f32]>> {
        self.0.get(&(identity, input.to_string()))
    }
    pub fn insert(&self, identity: u64, input: String, v: Arc<[f32]>) {
        self.0.insert((identity, input), v);
    }
    pub fn clear(&self) {
        self.0.clear();
    }
}

/// Decrements the attached count when a worker ends.
pub struct Attached(Arc<Embedder>);

impl Drop for Attached {
    fn drop(&mut self) {
        self.0.attached.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Embedder {
    /// The state of a store whose dataset keeps its environment in `dataset_env`.
    pub(crate) fn of_dataset(dataset_env: EnvironmentSlot) -> Embedder {
        Embedder {
            dataset_env,
            ..Default::default()
        }
    }

    /// The environment of this store, else of its dataset, else of the process.
    pub fn env(&self) -> Arc<Environment> {
        let own = self.env.read().clone();
        own.or_else(|| self.dataset_env.read().clone())
            .unwrap_or_else(super::environment)
    }

    pub(crate) fn attach(self: &Arc<Self>) -> Attached {
        self.attached.fetch_add(1, Ordering::SeqCst);
        Attached(self.clone())
    }

    /// Whether a worker thread runs.
    pub fn attached(&self) -> bool {
        self.attached.load(Ordering::SeqCst) > 0
    }

    /// Claim the right to start this store's worker thread: `true` once.
    pub fn claim_spawn(&self) -> bool {
        !self.spawned.swap(true, Ordering::SeqCst)
    }

    /// Whether any index embeds.
    pub fn active(&self) -> bool {
        !self.works.lock().is_empty()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify();
        for work in self.works.lock().values_mut() {
            work.record.close_output();
        }
    }

    /// Wake the worker: there is work.
    pub(crate) fn notify(&self) {
        *self.signal.lock() = true;
        self.cv.notify_all();
    }

    /// Wait for work, at most `d`.
    pub(crate) fn wait(&self, d: Duration) {
        let mut s = self.signal.lock();
        if !*s && !self.is_closed() {
            self.cv.wait_for(&mut s, d);
        }
        *s = false;
    }

    /// Sleep `d` (a retry's backoff); `false` when the store closes meanwhile.
    pub(crate) fn sleep(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        let mut s = self.signal.lock();
        while !self.is_closed() {
            let now = Instant::now();
            if now >= end {
                return true;
            }
            self.cv.wait_for(&mut s, end - now);
        }
        false
    }
}

/// One pair of a batch and its inputs when the batch was prepared.
pub(crate) struct Item {
    pub pair: Pair,
    /// the commits that dirtied it
    pub dirty: Dirty,
    pub inputs: Vec<String>,
    pub subject: String,
}

/// A batch to embed: the pairs, and the distinct inputs to send.
pub struct Batch {
    pub(crate) index: String,
    /// the index's predicate
    pub(crate) target: String,
    /// the commit whose state the inputs were read from
    pub(crate) prepared_at: u64,
    /// whether the query source reads one subject's inputs with `?s` bound to it
    /// ([`Work::subject_local`], of the batch's epoch)
    pub(crate) subject_local: bool,
    pub(crate) epoch: u64,
    pub(crate) emb: EmbeddingConfig,
    pub(crate) dimension: usize,
    pub(crate) env: Arc<Environment>,
    pub(crate) items: Vec<Item>,
    pub(crate) cache: Arc<Embedder>,
}

/// What [`Store::embed_prepare`](crate::store::Store::embed_prepare) found.
pub enum Prepared {
    /// a batch to send
    Batch(Box<Batch>),
    /// some work done (a part of a full pass); call again
    Progress,
    /// nothing to do
    Idle,
    /// nothing to do before this long (a backoff or rate limit)
    Wait(Duration),
}

/// The vector (or why there is none) of each distinct input of a batch.
pub(crate) type Vectors = FxHashMap<String, Result<Arc<[f32]>, String>>;

/// A batch after its request.
pub struct Embedded {
    pub(crate) batch: Batch,
    /// the vector (or failure) of each distinct input
    pub(crate) vectors: Result<Vectors, CallError>,
    pub(crate) requests: u64,
    pub(crate) ms: f64,
    pub(crate) sent: u64,
    /// the characters of the inputs sent
    pub(crate) sent_chars: u64,
}

impl Batch {
    /// Ask the provider for the vectors of the batch's inputs (those not in the cache).
    /// `sleep` waits out retries and returns `false` when the store closes.
    pub fn run(self, sleep: &dyn Fn(Duration) -> bool) -> Embedded {
        let t0 = Instant::now();
        let identity = self.emb.identity(self.dimension);
        let mut vectors: FxHashMap<String, Result<Arc<[f32]>, String>> = FxHashMap::default();
        let mut todo: Vec<String> = Vec::new();
        for i in self.items.iter().flat_map(|i| i.inputs.iter()) {
            if vectors.contains_key(i) || todo.contains(i) {
                continue;
            }
            match self.cache.cache.get(identity, i) {
                Some(v) => {
                    vectors.insert(i.clone(), Ok(v));
                }
                None => todo.push(i.clone()),
            }
        }
        let mut requests = 0;
        let sent = todo.len() as u64;
        let sent_chars = todo.iter().map(|i| i.chars().count() as u64).sum();
        // at most `batchSize` inputs per request: a pair can have several
        let mut r = Ok(());
        for chunk in todo.chunks(self.emb.batch_size.max(1)) {
            match client::embed(
                &self.env,
                &self.emb,
                self.dimension,
                chunk,
                false,
                &Waits {
                    sleep,
                    control: None,
                },
                &mut requests,
            ) {
                Ok(got) => {
                    for (input, v) in chunk.iter().zip(got) {
                        let v = v.map(Arc::<[f32]>::from);
                        if let Ok(v) = &v {
                            self.cache.cache.insert(identity, input.clone(), v.clone());
                        }
                        vectors.insert(input.clone(), v);
                    }
                }
                Err(e) => {
                    r = Err(e);
                    break;
                }
            }
        }
        let r = r.map(|()| vectors);
        Embedded {
            vectors: r,
            requests,
            ms: t0.elapsed().as_secs_f64() * 1000.0,
            sent,
            sent_chars,
            batch: self,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work() -> Work {
        let emb = EmbeddingConfig::new("http://127.0.0.1:9/v1", "mock-model");
        let mut w = Work::new("docs", "http://example.org/emb", 4, emb, None, 0, 1);
        w.pass = None;
        w
    }

    fn pair(i: u64) -> Pair {
        (Node::Inline(i), Node::Inline(0))
    }

    fn oldest(taken: Vec<(Pair, Dirty)>) -> Vec<(Pair, u64)> {
        taken.into_iter().map(|(p, d)| (p, d.oldest)).collect()
    }

    #[test]
    fn a_pair_keeps_its_oldest_commit() {
        let mut w = work();
        w.push(pair(1), 5);
        w.push(pair(2), 3);
        w.push(pair(1), 2);
        assert_eq!(w.applied(9), 1);
        assert_eq!(
            w.queued().collect::<Vec<_>>(),
            [(&pair(1), 2), (&pair(2), 3)]
        );
        assert_eq!(oldest(w.take(1)), [(pair(1), 2)]);
        w.in_flight = Some(2);
        assert_eq!(w.applied(9), 1);
        w.in_flight = None;
        assert_eq!(w.applied(9), 2);
        // a batch that goes back keeps the older commit of a pair queued again
        w.push_front(pair(2), Dirty::commit(1));
        assert_eq!(w.queued().collect::<Vec<_>>(), [(&pair(2), 1)]);
        assert_eq!(w.applied(9), 0);
        assert_eq!(oldest(w.take(5)), [(pair(2), 1)]);
        assert_eq!((w.backlog(), w.applied(9)), (0, 9));
    }

    #[test]
    fn a_pass_drops_the_pairs_it_covers() {
        let mut w = work();
        w.push(pair(1), 3);
        w.push(pair(2), 4);
        w.push(pair(2), 7);
        w.push(pair(3), 6);
        // the pass takes over the oldest commit of the pairs it drops
        assert_eq!(w.drop_covered(6), Some(3));
        assert_eq!(w.queued().collect::<Vec<_>>(), [(&pair(2), 4)]);
        assert_eq!(w.oldest_queued(), Some(4));
        assert_eq!(w.drop_covered(6), None);
    }

    #[test]
    fn passes_take_over_the_oldest_commit() {
        let mut w = work();
        w.push(pair(1), 3);
        w.push(pair(2), 8);
        w.promote(9, 9, Duration::ZERO);
        assert_eq!(w.backlog(), 0);
        let p = w.pass.as_ref().unwrap();
        assert_eq!((p.seq, p.upto), (3, 9));
        assert_eq!(w.applied(10), 2);
        // a commit the running pass's snapshot does not hold leaves a follow-up, and
        // the running pass goes on
        let store = crate::store::Store::in_memory(Default::default());
        w.pass.as_mut().unwrap().running = Some(RunningPass {
            snap: store.snapshot(),
            pairs: Vec::new(),
            pos: 0,
            query_inputs: None,
        });
        w.schedule_pass(10, 10, Duration::ZERO);
        w.schedule_pass(12, 12, Duration::ZERO);
        let p = w.pass.as_ref().unwrap();
        assert!(p.running.is_some());
        assert_eq!(p.seq, 3);
        let f = p.then.as_ref().unwrap();
        assert_eq!((f.seq, f.upto), (10, 12));
        assert_eq!(w.applied(13), 2);
        // the running pass ends and hands its pairs on: the follow-up holds `applied`
        let p = w.pass.take().unwrap().next().unwrap();
        assert_eq!((p.seq, p.upto), (10, 12));
        assert!(p.running.is_none() && p.then.is_none());
        w.pass = Some(p);
        assert_eq!(w.applied(13), 9);
    }

    #[test]
    fn a_promotion_during_a_running_pass_is_followed_by_another() {
        let mut w = work();
        let store = crate::store::Store::in_memory(Default::default());
        let snap = store.snapshot();
        let mut p = Pass::new(snap.commit, snap.commit, Instant::now(), Duration::ZERO);
        p.running = Some(RunningPass {
            snap: snap.clone(),
            pairs: Vec::new(),
            pos: 0,
            query_inputs: None,
        });
        w.pass = Some(p);
        // a batch whose commits the running snapshot holds comes back past the limit:
        // the running pass may have looked at its pairs already
        w.push(pair(1), snap.commit);
        let back = w.take(1);
        w.push(pair(2), snap.commit);
        assert!(w.requeue(back, Some(1), Duration::ZERO));
        let p = w.pass.as_ref().unwrap();
        assert!(p.running.is_some());
        let f = p.then.as_ref().expect("a follow-up pass");
        assert_eq!((f.seq, f.upto), (snap.commit, snap.commit));
    }

    #[test]
    fn promotion_keeps_the_pairs_a_pass_queued() {
        let mut w = work();
        for i in 0..5 {
            w.push_pass(pair(i), 2);
        }
        w.push(pair(1), 4);
        w.push(pair(9), 6);
        assert_eq!(
            (w.backlog(), w.commit_backlog(), w.pass_backlog()),
            (6, 2, 4)
        );
        w.promote(7, 7, Duration::ZERO);
        // the pairs commits queued go to the pass, with their commits
        assert_eq!((w.backlog(), w.commit_backlog()), (4, 0));
        let p = w.pass.as_ref().unwrap();
        assert_eq!((p.seq, p.upto), (2, 7));
        assert!(!w.queued_by_commit(&pair(1)));
        assert_eq!(
            w.queued().map(|(p, _)| p.clone()).collect::<Vec<_>>(),
            [0, 2, 3, 4].map(pair)
        );
    }

    #[test]
    fn a_failed_batch_that_overflows_the_backlog_promotes() {
        let mut w = work();
        for i in 0..4 {
            w.push(pair(i), 5);
        }
        let batch = w.take(4);
        // commits meanwhile, up to the limit
        for i in 10..15 {
            w.push(pair(i), 7);
        }
        w.push_pass(pair(20), 1);
        assert_eq!(w.commit_backlog(), 5);
        // within the limit, the batch goes back to the front in its order
        let mut w2 = work();
        for i in 10..12 {
            w2.push(pair(i), 7);
        }
        assert!(!w2.requeue(batch.clone(), Some(6), Duration::ZERO));
        assert_eq!(
            w2.queued().collect::<Vec<_>>(),
            [
                (&pair(0), 5),
                (&pair(1), 5),
                (&pair(2), 5),
                (&pair(3), 5),
                (&pair(10), 7),
                (&pair(11), 7)
            ]
        );
        assert!(w2.pass.is_none());
        // past it, a pass replaces the pairs commits queued and the batch
        assert!(w.requeue(batch.clone(), Some(6), Duration::ZERO));
        assert_eq!((w.backlog(), w.commit_backlog()), (1, 0));
        let p = w.pass.as_ref().unwrap();
        assert_eq!((p.seq, p.upto), (5, 7));
        assert_eq!(w.applied(9), 0);
        // without a limit (a predicate source) it always goes back
        let mut w3 = work();
        assert!(!w3.requeue(batch, None, Duration::ZERO));
        assert_eq!(w3.backlog(), 4);
    }
}
