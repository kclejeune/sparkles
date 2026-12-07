//! Incremental bulk loads staged outside the writer lock (spec R4, Wave 2 item 1).
//!
//! A bulk load into a dataset that holds data used to rebuild the whole generation
//! under the writer lock: every surviving row of the head went through the reference
//! builder again, with the sources. A staged load instead parses its sources and
//! encodes their quads against a private fork of the head's vocabulary
//! ([`Generation::memory_branch`]) without the lock, adds them to a copy of the head's
//! delta, and writes the merged generation as a compaction does
//! ([`Store::build_merged`]): a partial rewrite of the blocks the quads touch when they
//! add no terms, else the streaming full build, which remaps the head's blocks rather
//! than decoding their rows. Only when neither applies does the reference builder run,
//! still outside the lock.
//!
//! The writer lock is then taken to reconcile. When the head is still the one the stage
//! read (same commit, generation and blank node counter), the built generation is
//! published through the bulk commit's usual checks and publication
//! ([`Store::publish_bulk_generation`]), so guards, the change log, blank node
//! allocation, disk and quota checks, crash durability and receipts are those of the
//! unstaged path. When the head moved, the staged quads are decoded and encoded again
//! against the new head and the merge runs again, outside the lock, a bounded number of
//! times, and the last attempt runs under the lock so the load always finishes.
//!
//! The stage holds the encoded quads in memory, 32 bytes each plus their new terms,
//! so it is used only for sources that can be read again (bytes and files) whose
//! estimated size is at most [`STAGE_MAX_QUADS`] quads. A source that turns out larger
//! stops the stage, and the load runs the unstaged path from the start. Streams, dry
//! runs, graph-restricted writes, managed graph fences, private memory accounting, linked
//! or masked heads and empty heads also take the unstaged path.

use super::*;

/// The most quads a staged load holds in memory.
pub(super) const STAGE_MAX_QUADS: usize = 1 << 22;

/// The merges a staged load attempts outside the writer lock before its last attempt,
/// which holds the lock.
const OFF_LOCK_ATTEMPTS: usize = 2;

#[cfg(test)]
thread_local! {
    /// A smaller [`STAGE_MAX_QUADS`] for this thread's loads.
    pub(super) static STAGE_MAX_FOR_TEST: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Run on this thread between an off-lock merge and its reconciliation.
    #[allow(clippy::type_complexity)]
    pub(super) static BEFORE_RECONCILE_FOR_TEST: std::cell::RefCell<Option<Box<dyn FnMut(usize)>>> =
        const { std::cell::RefCell::new(None) };
    /// How the last staged load on this thread went: (merge kinds, off-lock attempts, under lock).
    pub(super) static LAST_STAGED_FOR_TEST: std::cell::RefCell<Option<(Vec<&'static str>, usize, bool)>> =
        const { std::cell::RefCell::new(None) };
}

fn stage_max() -> usize {
    #[cfg(test)]
    if let Some(n) = STAGE_MAX_FOR_TEST.with(|c| c.get()) {
        return n;
    }
    STAGE_MAX_QUADS
}

/// Encodes parsed quads against a private fork of a generation's vocabulary, as
/// [`WriteTxn::encode_quad`] encodes them against the store's: new terms go to the
/// fork's in-memory delta vocabulary and new blank nodes are numbered from the head's
/// counter.
struct StageEncoder {
    generation: Arc<Generation>,
    next_bnode: u64,
}

impl StageEncoder {
    fn intern_key(&mut self, key: &[u8]) -> Result<Id> {
        if let Ok(i) = self.generation.vocab.find(key) {
            return Ok(Id::vocab(i));
        }
        if let Some(i) = self.generation.dvocab.find(key) {
            return Ok(Id::delta(i));
        }
        self.generation.intern_delta_key(key)
    }

    fn new_bnode(&mut self) -> Id {
        let id = self.next_bnode;
        self.next_bnode += 1;
        Id::bnode(id)
    }

    fn relabel_cdt(
        &mut self,
        t: &Term,
        labels: &mut std::collections::HashMap<String, Id>,
    ) -> Option<Term> {
        crate::sparql::cdt::relabel_term(t, &mut |b| {
            let id = match labels.get(b) {
                Some(&id) => id,
                None => {
                    let id = self.new_bnode();
                    labels.insert(b.to_string(), id);
                    id
                }
            };
            id::bnode_label(id.payload())
        })
    }

    fn intern(&mut self, t: &Term) -> Result<Id> {
        crate::nesting::check_triple_term(t)?;
        if let Some(id) = id::inline_id(t) {
            return Ok(id);
        }
        let mut foreign = None;
        let mut key = Vec::new();
        id::write_term_key_with(t, &mut key, &mut |b| match parse_bnode_label(b.as_str()) {
            Some(id) => id.payload(),
            None => {
                foreign.get_or_insert_with(|| b.as_str().to_string());
                0
            }
        });
        if let Some(label) = foreign {
            return Err(Error::invalid(format!(
                "the blank node _:{label} is not a stored blank node and cannot be written as one"
            )));
        }
        if let Term::BlankNode(b) = t {
            return Ok(parse_bnode_label(b.as_str()).expect("checked above"));
        }
        self.intern_key(&key)
    }

    fn intern_scoped(
        &mut self,
        t: &Term,
        labels: &mut std::collections::HashMap<String, Id>,
    ) -> Result<Id> {
        let relabeled = self.relabel_cdt(t, labels);
        let t = relabeled.as_ref().unwrap_or(t);
        match t {
            Term::BlankNode(b) => {
                if let Some(&id) = labels.get(b.as_str()) {
                    return Ok(id);
                }
                let id = self.new_bnode();
                labels.insert(b.as_str().to_string(), id);
                Ok(id)
            }
            Term::Triple(_) => {
                crate::nesting::check_triple_term(t)?;
                let mut next = self.next_bnode;
                let mut key = Vec::new();
                id::write_term_key_with(t, &mut key, &mut |b| {
                    if let Some(id) = labels.get(b.as_str()) {
                        return id.payload();
                    }
                    let id = Id::bnode(next);
                    next += 1;
                    labels.insert(b.as_str().to_string(), id);
                    id.payload()
                });
                self.next_bnode = next;
                self.intern_key(&key)
            }
            t => self.intern(t),
        }
    }

    fn encode_quad(
        &mut self,
        q: &Quad,
        labels: &mut std::collections::HashMap<String, Id>,
    ) -> Result<[Id; 4]> {
        let s = match &q.subject {
            NamedOrBlankNode::NamedNode(n) => self.intern_key(&id::iri_key(n.as_str()))?,
            NamedOrBlankNode::BlankNode(b) => {
                self.intern_scoped(&Term::BlankNode(b.clone()), labels)?
            }
        };
        let p = self.intern_key(&id::iri_key(q.predicate.as_str()))?;
        let o = match &q.object {
            t @ (Term::BlankNode(_) | Term::Triple(_)) => self.intern_scoped(t, labels)?,
            Term::Literal(l) if crate::sparql::cdt::may_name_bnodes(l) => {
                self.intern_scoped(&q.object, labels)?
            }
            t => self.intern(t)?,
        };
        let g = match &q.graph_name {
            GraphName::DefaultGraph => Id::DEFAULT_GRAPH,
            GraphName::NamedNode(n) => self.intern_key(&id::iri_key(n.as_str()))?,
            GraphName::BlankNode(b) => self.intern_scoped(&Term::BlankNode(b.clone()), labels)?,
        };
        Ok([s, p, o, g])
    }
}

/// Quads staged against one head.
struct Stage {
    /// the head the quads were encoded against
    head: Arc<Snapshot>,
    commit: CommitInfo,
    /// the head's blank node counter when the stage read it
    next_bnode: u64,
    /// the head's generation with a private copy of its delta vocabulary, which holds
    /// the stage's new terms
    fork: Arc<Generation>,
    /// the staged quads, in the fork's ids, repeats included
    rows: Vec<[Id; 4]>,
    /// the blank node counter after the staged quads
    end_bnode: u64,
}

impl Stage {
    /// An empty stage on `head`, whose writer state is `commit` and `next_bnode`.
    fn on(head: Arc<Snapshot>, commit: CommitInfo, next_bnode: u64) -> (Stage, StageEncoder) {
        let mut fork = Generation::memory_branch(&head.generation, head.dvocab_len);
        // the fork reads the head's files: a partial rewrite copies them
        fork.dir = head.generation.dir.clone();
        fork.name = head.generation.name.clone();
        let fork = Arc::new(fork);
        (
            Stage {
                head,
                commit,
                next_bnode,
                fork: fork.clone(),
                rows: Vec::new(),
                end_bnode: next_bnode,
            },
            StageEncoder {
                generation: fork,
                next_bnode,
            },
        )
    }

    /// The head's state on the fork, with `delta`, at the head's commit.
    fn view(&self, store: &Store, delta: Delta) -> Snapshot {
        store
            .snapshot_of(self.fork.clone(), self.head.commit)
            .delta(delta)
            .dvocab_len(self.fork.dvocab.len())
            .cacheable(false)
            .change_log(None)
            .build()
    }

    /// Whether `w` and `current` are still the head this stage was encoded against.
    fn holds(&self, w: &WriterState, current: &Snapshot) -> bool {
        w.head == self.commit
            && w.next_bnode == self.next_bnode
            && current.commit == self.head.commit
            && current.generation.uid == self.head.generation.uid
            && current.dvocab_len == self.head.dvocab_len
    }

    /// The head's delta with the staged quads inserted, and how many of them were not in
    /// the head. A quad the head holds changes nothing, and one the head's delta deleted
    /// from the base undoes the deletion, as a transaction's insert does.
    fn delta(&self, check: &dyn Fn() -> Result<()>) -> Result<(Delta, u64)> {
        let fork = &self.fork;
        let spo = Perm::Spo.index();
        let mut delta = self.head.delta.clone();
        let mut fresh: Vec<[Id; 4]> = Vec::with_capacity(self.rows.len());
        let mut undeleted = 0u64;
        for (i, q) in self.rows.iter().enumerate() {
            if i % 65_536 == 65_535 {
                check()?;
            }
            let k = Perm::Spo.to_key(q);
            if delta.ins[spo].contains(&k) {
                continue;
            }
            if delta.del[spo].contains(&k) {
                apply(fork, &mut delta, q, true, true);
                undeleted += 1;
                continue;
            }
            // a quad that names a delta term is not in the base (see `WriteTxn::in_base`)
            let in_base = !q.iter().any(|id| id.tag() == Tag::Delta)
                && self
                    .head
                    .perm(Perm::Spo)
                    .contains(&self.head.cache, &Perm::Spo.to_key(q))?;
            if !in_base {
                fresh.push(*q);
            }
        }
        fresh.sort_unstable_by_key(|q| Perm::Spo.to_key(q));
        fresh.dedup();
        let added = fresh.len() as u64;
        if fresh.len() < 4096 {
            for q in &fresh {
                apply(fork, &mut delta, q, true, false);
            }
            return Ok((delta, added + undeleted));
        }
        // Many quads: each permutation's inserted keys are merged with the new ones in
        // order and the key set is built bottom-up, rather than by one insertion per key.
        let mut each = || check();
        let mut keys: Vec<crate::index::Key> =
            Vec::with_capacity(fresh.len() + delta.ins[spo].len());
        for perm in Perm::ALL {
            check()?;
            let mut new: Vec<crate::index::Key> = fresh.iter().map(|q| perm.to_key(q)).collect();
            new.sort_unstable();
            keys.clear();
            let mut old = delta.ins[perm.index()].iter().peekable();
            let mut new = new.into_iter().peekable();
            loop {
                match (old.peek(), new.peek()) {
                    (Some(a), Some(b)) if *a < b => keys.push(*old.next().expect("peeked")),
                    (Some(_), Some(_)) | (None, Some(_)) => keys.push(new.next().expect("peeked")),
                    (Some(_), None) => keys.push(*old.next().expect("peeked")),
                    (None, None) => break,
                }
            }
            let (set, _) = keyset::KeySet::from_sorted_dedup_checked(&keys, &mut each)?;
            delta.ins[perm.index()] = set;
        }
        drop(keys);
        for q in &fresh {
            if let Some((hs, ho)) =
                fork.is_rdf_reifies_triple_with(q[1], q[2], &crate::budgeted::Unlimited, 0)?
            {
                for h in [hs, ho].into_iter().flatten() {
                    delta.reifiers_ins.insert([q[3].0, h, q[0].0, q[2].0]);
                }
            }
        }
        delta.predicates = delta.predicates_from_keys().into_iter().collect();
        Ok((delta, added + undeleted))
    }

    /// The staged quads encoded again against `head`, whose writer state is `commit`
    /// and `next_bnode`. Each quad is read back as terms through this stage's fork and
    /// encoded as a parsed quad, with one label scope for all of them: the stage gave
    /// each blank node of each source its own id, so one id is one label.
    fn rebase(
        &self,
        store: &Store,
        head: Arc<Snapshot>,
        commit: CommitInfo,
        next_bnode: u64,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Stage> {
        let view = self.view(store, Delta::default());
        let (mut stage, mut enc) = Stage::on(head, commit, next_bnode);
        let mut labels = std::collections::HashMap::new();
        let mut ids: rustc_hash::FxHashMap<Id, Id> = Default::default();
        stage.rows.reserve_exact(self.rows.len());
        let term = |id: Id| {
            view.term(id)
                .ok_or_else(|| Error::Corrupt(format!("dangling staged id {id:?}")))
        };
        for (i, q) in self.rows.iter().enumerate() {
            if i % 65_536 == 65_535 {
                check()?;
            }
            let mut out = [Id::UNDEF; 4];
            for (slot, &id) in out.iter_mut().zip(q.iter()) {
                if let Some(&new) = ids.get(&id) {
                    *slot = new;
                    continue;
                }
                let new = if id == Id::DEFAULT_GRAPH {
                    id
                } else {
                    let t = term(id)?;
                    match &t {
                        Term::BlankNode(_) | Term::Triple(_) => {
                            enc.intern_scoped(&t, &mut labels)?
                        }
                        Term::Literal(l) if crate::sparql::cdt::may_name_bnodes(l) => {
                            enc.intern_scoped(&t, &mut labels)?
                        }
                        Term::NamedNode(n) => enc.intern_key(&id::iri_key(n.as_str()))?,
                        t => enc.intern(t)?,
                    }
                };
                ids.insert(id, new);
                *slot = new;
            }
            stage.rows.push(out);
        }
        stage.end_bnode = enc.next_bnode;
        Ok(stage)
    }
}

/// What a staged load read from its sources.
struct Parsed {
    stage: Stage,
    prefixes: BTreeMap<String, String>,
    quads: u64,
}

impl Store {
    /// Load `sources` as a staged incremental bulk load when the stage applies: `None`
    /// when it does not, before any source is read, or when a source turned out larger
    /// than the stage holds, in which case the sources are read again by the caller's
    /// unstaged path. The commit hook is taken only when the stage goes ahead.
    pub(super) fn load_bulk_staged(
        &self,
        entry: load_plan::Entry,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: &mut Option<crate::guard::CommitHook<'_>>,
    ) -> std::result::Result<Option<Receipt>, SparqlLoadError> {
        if !self
            .stage_applies(sources, o)
            .map_err(SparqlLoadError::Store)?
        {
            return Ok(None);
        }
        let skip_if_unchanged = entry == load_plan::Entry::SparqlLoad;
        // Capture the head under the writer lock, so that it is a committed head with
        // its blank node counter, and stop a running compaction as the unstaged path
        // does once it holds the lock.
        let captured = {
            let mut w = self.lock_writer(o).map_err(SparqlLoadError::Store)?;
            if w.poisoned {
                return Err(SparqlLoadError::Store(Error::Poisoned));
            }
            let head = self.snapshot();
            if head.commit != w.head.seq || head.is_empty() {
                return Ok(None);
            }
            if !skip_if_unchanged {
                w.tap = None;
            }
            (head, w.head, w.next_bnode)
        };
        self.compaction.rebuilding.store(true, Ordering::Relaxed);
        let _rebuilding = compaction::Rebuilding(&self.compaction.rebuilding);
        let Some(parsed) = self.stage_sources(sources, captured, o)? else {
            return Ok(None);
        };
        let hook = hook.take();
        self.publish_staged(parsed, kind, o, hook, skip_if_unchanged, sources)
            .map(Some)
    }

    /// Whether a bulk load of `sources` under `o` is staged (see the module's notes).
    fn stage_applies(&self, sources: &[Source], o: &crate::guard::WriteOptions) -> Result<bool> {
        if o.dry_run.is_some()
            || o.preview_as_new_branch
            || o.graphs.is_some()
            || self.private_memory.is_some()
            || sources.is_empty()
            || sources
                .iter()
                .any(|s| matches!(s.data, crate::io::SourceData::Reader(_)))
            || estimated_quads(sources) > stage_max() as u64
        {
            return Ok(false);
        }
        let head = self.snapshot();
        if head.is_empty()
            || head.mask.is_some()
            || head.generation.link.is_some()
            || head.generation.perm(Perm::Spo).blocks.is_empty()
        {
            return Ok(false);
        }
        Ok(self.capture_managed_admission(None)?.fence()?.is_none())
    }

    /// Parse `sources` and encode their quads against a fork of the captured head,
    /// without the writer lock. `None` when they hold more quads than a stage keeps.
    fn stage_sources(
        &self,
        sources: &[Source],
        (head, commit, next_bnode): (Arc<Snapshot>, CommitInfo, u64),
        o: &crate::guard::WriteOptions,
    ) -> std::result::Result<Option<Parsed>, SparqlLoadError> {
        let max = stage_max();
        let (mut stage, mut enc) = Stage::on(head, commit, next_bnode);
        let mut prefixes = BTreeMap::new();
        let mut quads = 0u64;
        let mut over = false;
        for s in sources {
            o.check().map_err(SparqlLoadError::Store)?;
            let mut labels = std::collections::HashMap::new();
            let mut sink_err: Option<Error> = None;
            let res = crate::io::parse_source_into(s, |q| {
                let step = (|| -> Result<()> {
                    quads += 1;
                    if quads % 65_536 == 1 {
                        o.check()?;
                    }
                    if stage.rows.len() >= max {
                        over = true;
                        return Err(Error::Cancelled);
                    }
                    stage.rows.push(enc.encode_quad(&q, &mut labels)?);
                    Ok(())
                })();
                if let Err(e) = step {
                    if !over {
                        sink_err = Some(e);
                    }
                    return Err(Error::Cancelled);
                }
                Ok(())
            });
            if over {
                tracing::debug!(
                    target: "sparkles::store",
                    "a bulk load holds more than {max} quads; it is loaded without a stage"
                );
                return Ok(None);
            }
            if let Some(e) = sink_err {
                return Err(SparqlLoadError::Store(e));
            }
            let p = res.map_err(|e| {
                classify_source_error(e, matches!(s.data, crate::io::SourceData::File(_)))
            })?;
            prefixes.extend(p);
        }
        stage.end_bnode = enc.next_bnode;
        Ok(Some(Parsed {
            stage,
            prefixes,
            quads,
        }))
    }

    /// Merge the stage into a generation and publish it as a bulk commit, staging again
    /// against the head while it moves (see the module's notes).
    fn publish_staged(
        &self,
        parsed: Parsed,
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: Option<crate::guard::CommitHook<'_>>,
        skip_if_unchanged: bool,
        sources: &[Source],
    ) -> std::result::Result<Receipt, SparqlLoadError> {
        let Parsed {
            mut stage,
            prefixes,
            quads,
        } = parsed;
        let check = || o.check();
        let mut kinds: Vec<&'static str> = Vec::new();
        for attempt in 0..=OFF_LOCK_ATTEMPTS {
            let held = attempt == OFF_LOCK_ATTEMPTS;
            // the last attempt holds the writer lock from the reconciliation on
            let mut locked = if held {
                let w = self.lock_writer(o).map_err(SparqlLoadError::Store)?;
                if w.poisoned {
                    return Err(SparqlLoadError::Store(Error::Poisoned));
                }
                let current = self.snapshot();
                if !stage.holds(&w, &current) {
                    stage = stage
                        .rebase(self, current, w.head, w.next_bnode, &check)
                        .map_err(SparqlLoadError::Store)?;
                }
                Some(w)
            } else {
                None
            };
            let name = match &locked {
                Some(w) => self.staged_generation_name(&stage.head, w),
                None => {
                    let w = self.lock_writer(o).map_err(SparqlLoadError::Store)?;
                    self.staged_generation_name(&stage.head, &w)
                }
            };
            let built = self.build_staged(&stage, &name, o, &mut kinds)?;
            #[cfg(test)]
            BEFORE_RECONCILE_FOR_TEST.with(|f| {
                if let Some(f) = f.borrow_mut().as_mut() {
                    f(attempt);
                }
            });
            let mut w = match locked.take() {
                Some(w) => w,
                None => match self.lock_writer(o) {
                    Ok(w) => w,
                    Err(e) => {
                        self.discard_staged(built.0);
                        return Err(SparqlLoadError::Store(e));
                    }
                },
            };
            if w.poisoned {
                self.discard_staged(built.0);
                return Err(SparqlLoadError::Store(Error::Poisoned));
            }
            let current = self.snapshot();
            if !stage.holds(&w, &current) {
                // The head moved while the merge ran outside the lock: encode the stage
                // again against it, also outside the lock, and merge again.
                self.discard_staged(built.0);
                debug_assert!(!held, "the head cannot move while the lock is held");
                let (commit, next_bnode) = (w.head, w.next_bnode);
                drop(w);
                stage = stage
                    .rebase(self, current, commit, next_bnode, &check)
                    .map_err(SparqlLoadError::Store)?;
                continue;
            }
            #[cfg(test)]
            LAST_STAGED_FOR_TEST.with(|c| *c.borrow_mut() = Some((kinds.clone(), attempt, held)));
            let (mut built, view) = built;
            // the store's bindings win over the sources', as in the unstaged build
            let mut combined = prefixes;
            combined.append(&mut built.meta.prefixes);
            built.meta.prefixes = combined;
            built.parsed = quads;
            return self.publish_staged_locked(
                &mut w,
                &stage,
                &view,
                built,
                kind,
                o,
                hook,
                skip_if_unchanged,
                sources,
            );
        }
        unreachable!("the last attempt holds the writer lock")
    }

    /// The name of the generation a staged load builds on `head`: above both the head's
    /// and any a compaction reserved. The number is reserved, so that a compaction that
    /// starts while the stage builds takes the next one.
    fn staged_generation_name(&self, head: &Snapshot, _w: &WriterState) -> String {
        if self.root.is_none() {
            return "mem".into();
        }
        let n = commit::generation_number(&head.generation.name)
            .max(self.compaction.reserved.load(Ordering::Relaxed))
            + 1;
        self.compaction.reserved.store(n, Ordering::Relaxed);
        format!("gen-{n:04}")
    }

    /// Build the merged generation of `stage` under `name`, without the writer lock
    /// unless the caller holds it. Returns it with the view whose ids its staged quads use.
    #[allow(clippy::type_complexity)]
    fn build_staged(
        &self,
        stage: &Stage,
        name: &str,
        o: &crate::guard::WriteOptions,
        kinds: &mut Vec<&'static str>,
    ) -> std::result::Result<(BuiltGeneration, Snapshot), SparqlLoadError> {
        let check = || o.check();
        let (delta, _) = stage.delta(&check).map_err(SparqlLoadError::Store)?;
        let view = stage.view(self, delta);
        self.failpoint("bulk-before-build-dir");
        let (dir, tmp) = match &self.root {
            Some(root) => {
                let dir = root.join(name);
                // Fence the creation of the build directory against a forced branch
                // deletion, as the unstaged build does, so that a deleted branch's
                // directory is never made again.
                let _fence = self.branching.sidecar_fence.read();
                self.check_branch_writable()
                    .map_err(SparqlLoadError::Store)?;
                if !root.is_dir() {
                    return Err(SparqlLoadError::Store(crate::branch::no_such_branch(
                        &self.branch_name(),
                    )));
                }
                if dir.exists() {
                    std::fs::remove_dir_all(&dir).map_err(|e| SparqlLoadError::Store(e.into()))?;
                }
                std::fs::create_dir_all(&dir).map_err(|e| SparqlLoadError::Store(e.into()))?;
                (dir, None)
            }
            None => {
                let t = tempfile::Builder::new()
                    .prefix("sparkles-mem-")
                    .tempdir()
                    .map_err(|e| SparqlLoadError::Store(e.into()))?;
                (t.path().to_path_buf(), Some(t))
            }
        };
        let interrupt = self
            .build_interrupt(Some(o.clone()), &dir)
            .unwrap_or_else(|| Arc::new(|| Ok(())));
        let built = (|| -> Result<IndexMeta> {
            if let Some((meta, how)) =
                self.build_merged(&view, &dir, stage.end_bnode, &interrupt)?
            {
                kinds.push(how);
                return Ok(meta);
            }
            kinds.push("reference");
            let mut bopts = self.build_options(&view.generation);
            bopts.first_bnode = stage.end_bnode;
            let builder = Builder::new(&dir, bopts)?.with_interrupt(interrupt.clone());
            write_snapshot(&builder, &view, None, |_| Ok(true), &[])?;
            builder.add_prefixes(self.prefixes());
            let meta = builder.finish()?;
            interrupt()?;
            Ok(meta)
        })();
        match built {
            Ok(meta) => Ok((
                BuiltGeneration {
                    dir,
                    name: name.to_string(),
                    tmp,
                    meta,
                    sourced: Some(Vec::new()),
                    retained_extra: Vec::new(),
                    parsed: 0,
                },
                view,
            )),
            Err(e) => {
                if self.root.is_some() {
                    let _ = std::fs::remove_dir_all(&dir);
                }
                self.quota.invalidate();
                if let Err(closed) = self.check_branch_writable() {
                    return Err(SparqlLoadError::Store(closed));
                }
                Err(SparqlLoadError::Store(e))
            }
        }
    }

    /// Remove a staged generation that will not be published.
    fn discard_staged(&self, built: BuiltGeneration) {
        drop(built.tmp);
        if self.root.is_some() {
            let _ = std::fs::remove_dir_all(&built.dir);
        }
        self.quota.invalidate();
    }

    /// Publish the merged generation `built` of `stage`, with the writer lock held and
    /// the head the one the stage was encoded against: the unstaged bulk commit's checks
    /// up to its build, then its publication.
    #[allow(clippy::too_many_arguments)]
    fn publish_staged_locked(
        &self,
        w: &mut WriterState,
        stage: &Stage,
        view: &Snapshot,
        mut built: BuiltGeneration,
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: Option<crate::guard::CommitHook<'_>>,
        skip_if_unchanged: bool,
        sources: &[Source],
    ) -> std::result::Result<Receipt, SparqlLoadError> {
        let snap = stage.head.clone();
        let refuse = |e: Error, built: BuiltGeneration| {
            self.discard_staged(built);
            Err(SparqlLoadError::Store(e))
        };
        // the checks `rebuild_locked_classified` makes before its build
        if let Err(e) = self.check_branch_writable() {
            return refuse(e, built);
        }
        if !skip_if_unchanged && let Err(e) = self.check_protected(kind) {
            return refuse(e, built);
        }
        let admitted = match self.capture_managed_admission(None) {
            Ok(a) => a,
            Err(e) => return refuse(e, built),
        };
        if let Err(e) = admitted.admit_ids(&snap, std::iter::empty(), None) {
            return refuse(e, built);
        }
        match admitted.fence() {
            Ok(None) => {}
            Ok(Some(_)) => {
                return refuse(
                    Error::Conflict(
                        "managed graphs were configured while the load was staged".into(),
                    ),
                    built,
                );
            }
            Err(e) => return refuse(e, built),
        }
        let configuration = admitted.configuration;
        let started = std::time::Instant::now();
        let prior = self.snapshot();
        if !skip_if_unchanged {
            w.tap = None;
        }
        let message = match o.message.as_ref() {
            Some(m) => match crate::annotations::validate_message(m) {
                Ok(m) => m,
                Err(e) => return refuse(e, built),
            },
            None => None,
        };
        // the durability the unstaged path makes sure of before its build
        let durable = (|| -> Result<()> {
            self.catalog.lock().sync()?;
            self.sync_change_log()?;
            #[cfg(feature = "text")]
            if let Some(ti) = self.text.load_full() {
                debug_assert!(
                    self.group.as_ref().is_some_and(|g| g.failed())
                        || ti.applied() <= self.current.load().commit
                );
                ti.checkpoint()?;
            }
            Ok(())
        })();
        if let Err(e) = durable {
            return refuse(e, built);
        }
        let change_cap = (!prior.is_empty())
            .then(|| self.bulk_change_cap())
            .flatten();
        let extra_over_cap = change_cap.is_some_and(|cap| (stage.rows.len() as u64) > cap);
        if change_cap.is_some() && !extra_over_cap {
            // the change log's candidates: the staged quads, in the view's ids
            built.retained_extra = stage.rows.clone();
        }
        let bulk = BulkCommit {
            hook,
            kind,
            net_del: 0,
            start_len: snap.len(),
            default_graph: sources_reach_default_graph(sources),
            admission: None,
            skip_if_unchanged,
            staged_prefixes: BTreeMap::new(),
            required_prefixes: BTreeSet::new(),
            drop_all: false,
        };
        self.publish_bulk_generation(
            w,
            &snap,
            view,
            built,
            BulkPublish {
                txn_log: None,
                o,
                as_new_branch: false,
                bulk,
                configuration,
                started,
                prior,
                message,
                dry: None,
                change_cap,
                extra_over_cap,
                drop_graphs: &[],
                prior_dropped: None,
            },
        )
        .map(|(_, receipt, _)| receipt)
    }
}

#[cfg(test)]
#[path = "staged_load_tests.rs"]
mod tests;
