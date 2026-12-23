//! The entity index is derived from one RDF snapshot. A live index can move
//! forward by one commit under its own lock. A busy reader never blocks a
//! writer: a missed revision, bulk switch or failed update forces a fresh
//! build on the next search. Private and restricted snapshots never share it.
use super::TextConfig;
use super::imp::{graph_name, string_literal, text_err};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::index::Perm;
use crate::sparql::ctx::Ctx;
use crate::sparql::plan::{GraphFilter, PathEnd, TextSpec};
use crate::sparql::table::{Table, VarId};
use crate::store::Snapshot;
use parking_lot::Mutex;
use rustc_hash::FxHashSet;
use sparkles_text::entity::{
    EntityDocument, EntityError, EntityId, EntityIndex, EntityMemoryBudget, EntitySearchOptions,
    GraphFilter as Scope,
};

#[derive(Default)]
pub(super) struct Cache(Mutex<Option<Box<Index>>>);

struct Index {
    generation: u64,
    seq: u64,
    config: TextConfig,
    index: EntityIndex,
    bytes: u64,
    rebuild_at: u64,
    lease: Option<sparkles_budget::MemoryLease>,
}

fn key(id: Id) -> String {
    if id == Id::DEFAULT_GRAPH {
        return super::DEFAULT_GRAPH_IRI.to_string();
    }
    // Fixed-width big-endian base 64, with an ascending ASCII alphabet.
    // Preserve the numeric tie order of hex keys and keep the default
    // graph sentinel after every numeric key. Entity v4 stores numeric fast fields.
    let mut out = String::with_capacity(11);
    for shift in (0..=60).rev().step_by(6) {
        out.push(char::from(b'0' + ((id.0 >> shift) & 63) as u8));
    }
    out
}

fn decode(key: &str) -> Result<Id> {
    if key == super::DEFAULT_GRAPH_IRI {
        return Ok(Id::DEFAULT_GRAPH);
    }
    if key.len() != 11
        || key.as_bytes()[0] > b'?'
        || !key.bytes().all(|c| (b'0'..=b'o').contains(&c))
    {
        return Err(text_err("invalid entity id"));
    }
    Ok(Id(key
        .bytes()
        .fold(0, |n, c| (n << 6) | u64::from(c - b'0'))))
}

fn entity(s: Id, g: Id) -> EntityDocument {
    EntityDocument::new(EntityId::in_graph(key(s), key(g)))
}

const PAGE: usize = 128;

struct PredicatePage {
    lower: Option<[u64; 4]>,
    rows: std::vec::IntoIter<[u64; 4]>,
    // A private view masks individual predicate rows before grouping.
    // Masking only the completed documents would leave hidden terms in
    // field lengths, document frequencies and stored values.
    visible: u128,
}

impl PredicatePage {
    fn new(p: Id) -> Self {
        Self {
            lower: Some([p.0, 0, 0, 0]),
            rows: Vec::new().into_iter(),
            visible: 0,
        }
    }

    fn next(&mut self, ctx: &Ctx) -> Result<Option<[Id; 4]>> {
        loop {
            if self.visible != 0 {
                let skip = self.visible.trailing_zeros() as usize;
                self.visible = (self.visible >> skip) >> 1;
                return Ok(self.rows.nth(skip).map(|k| Perm::Pso.to_quad(&k)));
            }
            let Some(lo) = self.lower.take() else {
                return Ok(None);
            };
            let hi = [lo[0], u64::MAX, u64::MAX, u64::MAX];
            self.rows = Vec::new().into_iter();
            let mut page = Vec::with_capacity(PAGE);
            ctx.snap.scan_between_checked(
                Perm::Pso,
                lo,
                hi,
                || ctx.check(),
                |chunk| {
                    match chunk {
                        crate::store::Chunk::Row(k) => page.push(k),
                        crate::store::Chunk::Block(b, start, end) => {
                            page.extend((start..end).take(PAGE - page.len()).map(|i| b.key(i)));
                        }
                    }
                    Ok(page.len() < PAGE)
                },
            )?;
            if page.len() == PAGE {
                let mut k = page[PAGE - 1];
                for j in (1..4).rev() {
                    if k[j] != u64::MAX {
                        k[j] += 1;
                        self.lower = Some(k);
                        break;
                    }
                    k[j] = 0;
                }
            }
            if page.is_empty() {
                return Ok(None);
            }
            self.visible = u128::MAX >> (PAGE - page.len());
            if ctx.graphs.is_some() || ctx.snap.mask.is_some() {
                for (i, k) in page.iter().enumerate() {
                    let q = Perm::Pso.to_quad(k);
                    if ctx
                        .graphs
                        .as_ref()
                        .is_some_and(|a| !a.readable_id(&ctx.snap, q[3]))
                        || ctx
                            .snap
                            .mask
                            .as_ref()
                            .is_some_and(|m| m.hides(&q.map(|id| id.0)))
                    {
                        self.visible &= !(1u128 << i);
                    }
                }
            }
            self.rows = page.into_iter();
        }
    }
}

// A durable entity directory is immutable. Only an exact, unmodified
// physical generation may publish or reuse it. In particular, equal commit
// numbers on sibling branches do not imply equal term id domains. WAL and
// private reads continue to build from their visible predicate ranges.
fn disk_path(snap: &Snapshot, config: &TextConfig) -> Option<std::path::PathBuf> {
    if !snap.cacheable
        || snap.historical
        || snap.mask.is_some()
        || snap.derived_layer().is_some()
        || snap.generation.link.is_some()
        || !snap.delta.ins[0].is_empty()
        || !snap.delta.del[0].is_empty()
    {
        return None;
    }
    let dir = snap.generation.dir.as_ref()?;
    let (dataset, commit, _) = crate::commit::read_gen_commit(dir).ok()??;
    if dataset != snap.dataset_id
        || commit.seq != snap.commit
        || commit.quads != snap.generation.meta.quads
    {
        return None;
    }
    let digest = super::imp::config_hash(config);
    Some(dir.join(format!(
        "entities-v4-{}-{}-{}-{}-{}",
        dataset, snap.branch_id, snap.commit, snap.generation.meta.terms, digest
    )))
}

#[cfg(test)]
thread_local! {
    static STAGING_BARRIER: std::cell::RefCell<Option<std::sync::Arc<std::sync::Barrier>>> = const { std::cell::RefCell::new(None) };
}

impl Index {
    fn build(
        ctx: &Ctx,
        config: &TextConfig,
        private: bool,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Self> {
        let snap = &ctx.snap;
        let entities = config
            .entities
            .as_ref()
            .ok_or_else(|| Error::invalid("text:entity requires configured entity fields"))?;
        let budget = EntityMemoryBudget::default();
        let bytes = budget.writer_heap_bytes as u64;
        let lease = if private {
            admit(bytes)?;
            None
        } else {
            snap.cache.retained.reserve(bytes)?
        };
        let path = if private {
            None
        } else {
            disk_path(snap, config)
        };
        let validate = |index: &EntityIndex| -> Result<()> {
            if index.config() != &entities.0 {
                return Err(text_err(
                    "entity configuration does not match this generation",
                ));
            }
            for (name, fingerprint) in index.dictionaries() {
                if config.dictionaries.get(name) != Some(fingerprint) {
                    return Err(text_err(format!(
                        "dictionary {name} changed, rebuild the text index"
                    )));
                }
            }
            Ok(())
        };
        let open = |dir: &std::path::Path, mut lease| -> Result<Self> {
            // Opening Tantivy also opens its segments and dictionaries.
            // Admit their retained charge before any of that work.
            let mut file = std::fs::File::open(dir.join("retained.v4"))?;
            if file.metadata()?.len() != 8 {
                return Err(text_err("invalid entity retained size marker"));
            }
            let mut marker = [0u8; 8];
            std::io::Read::read_exact(&mut file, &mut marker)?;
            let bytes = u64::from_le_bytes(marker).max(bytes);
            snap.cache.retained.resize(&mut lease, bytes)?;
            let index = EntityIndex::open_read_only(dir).map_err(text_err)?;
            validate(&index)?;
            Ok(Self {
                generation: snap.generation.uid,
                seq: snap.commit,
                config: config.clone(),
                index,
                bytes,
                rebuild_at: bytes,
                lease,
            })
        };
        if let Some(dir) = path.as_ref().filter(|p| p.exists()) {
            return open(dir, lease);
        }
        #[cfg(test)]
        if let Some(barrier) = STAGING_BARRIER.take() {
            barrier.wait();
        }
        // Stage under the generation so the final rename is atomic. A
        // read-only store can still build the ordinary in-memory cache.
        let stage = path.as_ref().and_then(|p| {
            tempfile::Builder::new()
                .prefix(".entity-build-")
                .tempdir_in(p.parent()?)
                .ok()
        });
        let index = if let Some(temp) = &stage {
            EntityIndex::create_with_budget(temp.path().join("index"), entities.0.clone(), budget)
        } else {
            EntityIndex::in_ram_with_budget(entities.0.clone(), budget)
        }
        .map_err(text_err)?;
        validate(&index)?;
        let mut state = Self {
            generation: snap.generation.uid,
            seq: snap.commit,
            config: config.clone(),
            index,
            bytes,
            rebuild_at: u64::MAX,
            lease,
        };
        // Merge the PSO ranges by subject, then predicate and object.
        // Graph is last in PSO, so keep a document per graph until the
        // entire subject is complete, including across page boundaries.
        let mut predicates = entities
            .0
            .fields
            .iter()
            .flat_map(|f| &f.predicates)
            .filter_map(|iri| snap.lookup_iri(iri).map(|id| (id, iri.as_str())))
            .collect::<Vec<_>>();
        predicates.sort_unstable();
        predicates.dedup_by_key(|p| p.0);
        let _pages = ctx.charge(
            (predicates.len() as u64)
                .saturating_mul((size_of::<PredicatePage>() + PAGE * 32 + 64) as u64),
        )?;
        let mut scans = predicates
            .iter()
            .map(|&(p, _)| PredicatePage::new(p))
            .collect::<Vec<_>>();
        let mut current = None;
        let mut docs = std::collections::BTreeMap::new();
        let scratch = ctx.charge(0)?;
        // Even unique keys can collide in the stream Bloom filter. Each
        // write needs at most one delete. Commit at the cap, before accepting
        // the next complete document. The index stays private until built.
        let flush = |state: &mut Self, doc| -> Result<()> {
            state
                .index
                .index_entities_streaming([doc])
                .map_err(text_err)?;
            if state.index.pending_deletes() == budget.max_pending_deletes {
                ctx.check()?;
                state.index.commit().map_err(text_err)?;
            }
            Ok(())
        };
        let mut queue = std::collections::BinaryHeap::with_capacity(scans.len());
        for (i, scan) in scans.iter_mut().enumerate() {
            if let Some(key) = scan.next(ctx)? {
                queue.push(std::cmp::Reverse((key, i)));
            }
        }
        while let Some(std::cmp::Reverse((q, i))) = queue.pop() {
            ctx.check()?;
            if let Some(key) = scans[i].next(ctx)? {
                queue.push(std::cmp::Reverse((key, i)));
            }
            let [s, _, _, g] = q;
            if current != Some(s) {
                for (_, doc) in std::mem::take(&mut docs) {
                    flush(&mut state, doc)?;
                }
                scratch.resize(0)?;
                current = Some(s);
            }
            let mut doc = docs.remove(&g);
            let new = doc.is_none();
            state.append(snap, &q, predicates[i].1, &mut doc, private, admit)?;
            if let Some(doc) = doc {
                if new {
                    scratch.add(128 + size_of::<EntityDocument>() as u64)?;
                }
                docs.insert(g, doc);
            }
        }
        for (_, doc) in docs {
            flush(&mut state, doc)?;
        }
        ctx.check()?;
        state.index.commit().map_err(text_err)?;
        if let (Some(temp), Some(path)) = (stage, path) {
            let dir = temp.path().join("index");
            drop(state.index);
            let mut marker = std::fs::File::create_new(dir.join("retained.v4"))?;
            std::io::Write::write_all(&mut marker, &state.bytes.to_le_bytes())?;
            marker.sync_all()?;
            drop(marker);
            crate::store::sync_dir(&dir)?;
            ctx.check()?;
            match std::fs::rename(&dir, &path) {
                Ok(()) => crate::store::sync_dir(path.parent().expect("generation directory"))?,
                // Another snapshot can finish the same immutable generation
                // while we stage it. Admit and validate the winner as on reopen.
                Err(_) if path.is_dir() => {}
                Err(e) => return Err(e.into()),
            }
            return open(&path, state.lease);
        }
        // A replacement leaves the old segment charged until the next build.
        // Bound this overestimate even when the same subject changes repeatedly.
        state.rebuild_at = state.bytes.saturating_mul(2);
        Ok(state)
    }

    fn append(
        &mut self,
        snap: &Snapshot,
        q: &[Id; 4],
        predicate: &str,
        doc: &mut Option<EntityDocument>,
        private: bool,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        let [s, _, o, g] = *q;
        let mut fields = self
            .index
            .config()
            .fields_for_predicate(predicate)
            .peekable();
        if fields.peek().is_none() {
            return Ok(());
        }
        let Some(bytes) = snap.key(o) else {
            return Ok(());
        };
        let Some((value, _)) = string_literal(&bytes) else {
            return Ok(());
        };
        for field in fields {
            if doc.is_none() {
                let Some(graph) = graph_name(snap, g) else {
                    return Ok(());
                };
                if !self.config.graphs.include.contains(&graph)
                    || self.config.graphs.exclude.contains(&graph)
                {
                    return Ok(());
                }
            }
            // Reserve before copying the value, including token and postings
            // space. Incremental replacements retain old segment bytes until merge.
            self.bytes = self.bytes.saturating_add(512 + 32 * value.len() as u64);
            if private {
                admit(self.bytes)?;
            } else {
                snap.cache.retained.resize(&mut self.lease, self.bytes)?;
            }
            doc.get_or_insert_with(|| entity(s, g))
                .add_value(&field.name, value);
        }
        Ok(())
    }

    fn update(&mut self, snap: &Snapshot, touched: &[([Id; 4], bool)]) -> Result<()> {
        // Large bulk changes are cheaper to handle as a fresh predicate scan.
        if self.index.is_read_only() || touched.len() > 16_384 {
            return Err(text_err("rebuild entity index after bulk change"));
        }
        let mut changed = FxHashSet::default();
        for ([s, p, _, g], _) in touched {
            if let Some(oxrdf::Term::NamedNode(pred)) = snap.term(*p)
                && self
                    .index
                    .config()
                    .fields_for_predicate(pred.as_str())
                    .next()
                    .is_some()
            {
                changed.insert((*s, *g));
            }
        }
        if !changed.is_empty() {
            for (s, g) in changed {
                let mut doc = None;
                snap.for_each_quad_in(&[g.0, s.0], |q| {
                    let Some(oxrdf::Term::NamedNode(pred)) = snap.term(q[1]) else {
                        return Ok(());
                    };
                    self.append(snap, q, pred.as_str(), &mut doc, false, &mut |_| Ok(()))
                })?;
                if self.bytes >= self.rebuild_at {
                    return Err(text_err(
                        "rebuild entity index to reclaim replaced documents",
                    ));
                }
                self.index
                    .upsert_entity(doc.unwrap_or_else(|| entity(s, g)))
                    .map_err(text_err)?;
            }
            self.index.commit().map_err(text_err)?;
        }
        self.seq = snap.commit;
        Ok(())
    }
}

impl Cache {
    pub(super) fn update(&self, snap: &Snapshot, touched: &[([Id; 4], bool)]) {
        let Some(mut slot) = self.0.try_lock() else {
            return;
        };
        if let Some(state) = slot.as_mut()
            && (state.generation != snap.generation.uid
                || state.seq.checked_add(1) != Some(snap.commit)
                || state.update(snap, touched).is_err())
        {
            *slot = None;
        }
    }
}

struct Hit {
    subject: Id,
    graph: Id,
    score: f32,
    rank: usize,
}

pub(crate) struct Reader {
    hits: std::vec::IntoIter<Hit>,
    vars: Vec<VarId>,
    spec: TextSpec,
}

impl Reader {
    pub(super) fn open(
        ctx: &Ctx,
        spec: &TextSpec,
        vars: &[VarId],
        subjects: Option<&[Id]>,
        lenient: bool,
        charge: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Option<Self>> {
        ctx.check()?;
        let snap = &ctx.snap;
        let view = snap
            .text
            .as_ref()
            .ok_or_else(|| Error::invalid("text:entity requires a full-text index"))?;
        if view.uncommitted {
            return Err(super::uncommitted_changes());
        }
        let base = view.overlay_base.as_deref().unwrap_or(snap);
        let base_view = base
            .text
            .as_ref()
            .ok_or_else(|| text_err("missing base text index"))?;
        let source = match &base_view.source {
            super::ViewSource::Pin(p) => p.open(ctx)?,
            _ => base_view.as_ref(),
        };
        let shared = &source.ready(base.commit)?.index;
        if source.seq != base.commit {
            return Err(text_err("stale entity index"));
        }
        source.resolved()?;
        let cacheable = snap.cacheable
            && !snap.historical
            && view.overlay_base.is_none()
            && snap.mask.is_none()
            && ctx.graphs.as_ref().is_none_or(|a| a.reads_everything());
        let mut slot = if cacheable {
            loop {
                if let Some(slot) = shared
                    .entities
                    .0
                    .try_lock_for(std::time::Duration::from_millis(10))
                {
                    break Some(slot);
                }
                ctx.check()?;
            }
        } else {
            None
        };
        let private_charge = ctx.charge(0)?;
        let private;
        let state = if let Some(slot) = slot.as_mut() {
            if slot
                .as_ref()
                .is_none_or(|s| s.generation != snap.generation.uid || s.seq != snap.commit)
            {
                **slot = None;
                **slot = Some(Box::new(Index::build(
                    ctx,
                    &shared.config,
                    false,
                    &mut |_| Ok(()),
                )?));
            }
            slot.as_deref().unwrap()
        } else {
            private = Index::build(ctx, &shared.config, true, &mut |n| private_charge.resize(n))?;
            &private
        };
        // The caller's ids are borrowed. Reserve the additional encoded
        // keys, Tantivy terms and filter sets before collecting them.
        // The search callback separately admits the per-segment bitsets.
        let graph_keys = match &spec.graph {
            GraphFilter::Default | GraphFilter::One(_) => 1,
            graph => graph.set_ids().map_or(0, <[u64]>::len),
        };
        let keys = graph_keys.saturating_add(subjects.map_or(0, <[Id]>::len));
        let scratch = ctx.charge((keys as u64).saturating_mul(256))?;
        let graph = match &spec.graph {
            GraphFilter::All => Scope::All,
            GraphFilter::Default => Scope::Only(vec![key(Id::DEFAULT_GRAPH)]),
            GraphFilter::Named => Scope::NamedOnly,
            GraphFilter::One(g) => Scope::Only(vec![key(Id(*g))]),
            g => Scope::Only(g.set_ids().unwrap().iter().map(|&id| key(Id(id))).collect()),
        };
        let opts = EntitySearchOptions {
            graph,
            subject: match spec.subject {
                PathEnd::Const(s) => Some(key(s)),
                _ => None,
            },
            subjects: subjects.map(|ids| ids.iter().copied().map(key).collect()),
            limit: spec.limit,
            max_hits: Some(shared.config.max_hits),
            ..Default::default()
        };
        ctx.check()?;
        let upper = state.index.document_upper_bound().min(
            spec.limit
                .unwrap_or(shared.config.max_hits)
                .min(shared.config.max_hits) as u64,
        );
        charge(upper.saturating_mul(256))?;
        let result = state.index.search_controlled(&spec.query, &opts, |extra| {
            ctx.check()?;
            if extra != 0 {
                scratch.add(extra as u64)?;
            }
            Ok::<_, Error>(())
        })?;
        drop(slot);
        drop(opts);
        drop(scratch);
        ctx.check()?;
        let raw = match result {
            Ok(h) => h,
            Err(EntityError::QueryParse(_) | EntityError::UnknownField { .. }) if lenient => {
                return Ok(None);
            }
            Err(EntityError::HitLimitExceeded { limit }) => {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Rows,
                    limit: limit as u64,
                    requested: (limit as u64).saturating_add(1),
                }));
            }
            Err(e) => return Err(text_err(e)),
        };
        ctx.check_output_rows(raw.len())?;
        let mut hits = Vec::with_capacity(raw.len());
        for h in raw {
            ctx.check()?;
            let subject = decode(&h.id.subject)?;
            hits.push(Hit {
                subject,
                graph: decode(&h.id.graph)?,
                score: h.score,
                rank: h.rank,
            });
        }
        charge((hits.capacity() * size_of::<Hit>()) as u64)?;
        Ok(Some(Self {
            hits: hits.into_iter(),
            vars: vars.to_vec(),
            spec: spec.clone(),
        }))
    }

    pub(super) fn remaining(&self) -> usize {
        self.hits.len()
    }

    pub(super) fn next(&mut self, ctx: &Ctx, cap: usize, table: &mut Table) -> Result<bool> {
        let mut row = vec![Id::UNDEF; self.vars.len()];
        while table.len() < cap {
            let Some(hit) = self.hits.next() else {
                break;
            };
            ctx.check()?;
            let mut valid = true;
            row.fill(Id::UNDEF);
            for (var, value) in [
                (
                    match self.spec.subject {
                        PathEnd::Var(v) => Some(v),
                        _ => None,
                    },
                    hit.subject,
                ),
                (self.spec.graph_var, hit.graph),
                (
                    self.spec.score,
                    ctx.intern_value(&crate::sparql::value::Value::Float(hit.score.into())),
                ),
                (self.spec.rank, Id::from_i64(hit.rank as i64).unwrap()),
            ] {
                if let Some(col) = self.vars.iter().position(|&v| Some(v) == var) {
                    valid &= row[col] == Id::UNDEF || row[col] == value;
                    row[col] = value;
                }
            }
            if valid {
                table.push_row(&row);
            }
        }
        Ok(self.hits.len() == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk_fixture() -> (tempfile::TempDir, crate::store::Store, TextConfig) {
        use crate::store::{Store, StoreOptions};
        use sparkles_text::entity::{EntityConfig, EntityFieldConfig};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        crate::sparql::update::update(
            &store,
            r#"INSERT DATA { <urn:s> <urn:p> "fox" }"#,
            &Default::default(),
        )
        .unwrap();
        store.compact().unwrap();
        let cfg = TextConfig {
            entities: Some(
                EntityConfig::new(vec![EntityFieldConfig::new("label", ["urn:p"])])
                    .try_into()
                    .unwrap(),
            ),
            ..Default::default()
        };
        (dir, store, cfg)
    }

    #[test]
    fn entity_reopen_admits_marker_before_reading_metadata() {
        let (_dir, store, cfg) = disk_fixture();
        let ctx = Ctx::new(store.snapshot());
        let dir = disk_path(&ctx.snap, &cfg).unwrap();
        drop(Index::build(&ctx, &cfg, false, &mut |_| Ok(())).unwrap());
        let limit = EntityMemoryBudget::default().writer_heap_bytes as u64 + 4096;
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, limit).unwrap();
        store.bind_bulk_pool(&pool);
        std::fs::write(dir.join("retained.v4"), (limit + 1).to_le_bytes()).unwrap();
        std::fs::write(dir.join("entity.meta"), b"invalid").unwrap();
        assert!(matches!(Index::build(&ctx, &cfg, false, &mut |_| Ok(())),
            Err(Error::BudgetExceeded(crate::Budget { kind: crate::BudgetKind::ServerMemory, requested, .. })) if requested > limit));
    }

    #[test]
    fn concurrent_entity_builds_reuse_the_published_generation() {
        let (_dir, store, cfg) = disk_fixture();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let run = || {
            let ctx = Ctx::new(store.snapshot());
            STAGING_BARRIER.set(Some(barrier.clone()));
            let state = Index::build(&ctx, &cfg, false, &mut |_| Ok(())).unwrap();
            assert!(state.index.is_read_only());
            let hits = state
                .index
                .search("fox", &EntitySearchOptions::default())
                .unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(
                decode(&hits[0].id.subject).unwrap(),
                ctx.snap.lookup_iri("urn:s").unwrap()
            );
            state.bytes
        };
        std::thread::scope(|scope| {
            let other = scope.spawn(run);
            assert_eq!(run(), other.join().unwrap());
        });
    }

    #[test]
    fn entity_generation_reopens_and_refuses_an_unknown_version() {
        let (_dir, store, cfg) = disk_fixture();
        let ctx = Ctx::new(store.snapshot());
        let path = disk_path(&ctx.snap, &cfg)
            .expect("clean generation")
            .join("entity.meta");
        let build = || Index::build(&ctx, &cfg, false, &mut |_| Ok(()));
        for _ in 0..2 {
            let state = build().unwrap();
            assert!(state.index.is_read_only());
            let hits = state
                .index
                .search("fox", &EntitySearchOptions::default())
                .unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(
                decode(&hits[0].id.subject).unwrap(),
                ctx.snap.lookup_iri("urn:s").unwrap()
            );
        }
        let mut meta = std::fs::read(&path).unwrap();
        assert_eq!(&meta[8..12], &4u32.to_le_bytes());
        meta[8..12].copy_from_slice(&99u32.to_le_bytes());
        std::fs::write(path, meta).unwrap();
        assert!(build().is_err());
    }

    #[test]
    fn compact_keys_round_trip_in_numeric_order() {
        let ids = [0, 1, 63, 64, u32::MAX as u64, 1 << 63, u64::MAX];
        let mut last = String::new();
        for id in ids.map(Id) {
            if id == Id::DEFAULT_GRAPH {
                continue;
            }
            let encoded = key(id);
            assert!(encoded > last);
            assert_eq!(decode(&encoded).unwrap(), id);
            last = encoded;
        }
        assert_eq!(decode(&key(Id::DEFAULT_GRAPH)).unwrap(), Id::DEFAULT_GRAPH);
    }
}
