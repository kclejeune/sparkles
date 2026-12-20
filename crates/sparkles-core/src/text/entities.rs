//! The entity index is derived from one RDF snapshot. A live index can move
//! forward by one commit under its own lock. A busy reader never blocks a
//! writer: a missed revision, bulk switch or failed update forces a fresh
//! build on the next search. Private and restricted snapshots never share it.
use super::TextConfig;
use super::imp::{graph_name, string_literal, text_err};
use crate::error::{Error, Result};
use crate::id::Id;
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
    format!("{:016x}", id.0)
}

fn decode(key: &str) -> Result<Id> {
    if key == super::DEFAULT_GRAPH_IRI {
        return Ok(Id::DEFAULT_GRAPH);
    }
    u64::from_str_radix(key, 16).map(Id).map_err(text_err)
}

fn entity(s: Id, g: Id) -> EntityDocument {
    EntityDocument::new(EntityId::in_graph(key(s), key(g)))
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
        let index =
            EntityIndex::in_ram_with_budget(entities.0.clone(), budget).map_err(text_err)?;
        for (name, fingerprint) in index.dictionaries() {
            if config.dictionaries.get(name) != Some(fingerprint) {
                return Err(text_err(format!(
                    "dictionary {name} changed, rebuild the text index"
                )));
            }
        }
        let mut state = Self {
            generation: snap.generation.uid,
            seq: snap.commit,
            config: config.clone(),
            index,
            bytes,
            rebuild_at: u64::MAX,
            lease,
        };
        // GSPO makes all values of a subject in a graph consecutive, even
        // when several predicates contribute to the same field.
        let mut current = None;
        let mut doc = None;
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
        snap.for_each_quad(|q| {
            ctx.check()?;
            let [s, _, _, g] = *q;
            if current != Some((s, g)) {
                if let Some(previous) = doc.take() {
                    flush(&mut state, previous)?;
                }
                current = Some((s, g));
            }
            if ctx.graphs.as_ref().is_some_and(|a| !a.readable_id(snap, g))
                || snap
                    .mask
                    .as_ref()
                    .is_some_and(|m| m.hides(&q.map(|id| id.0)))
            {
                return Ok(());
            }
            state.append(snap, q, &mut doc, private, admit)
        })?;
        if let Some(last) = doc {
            flush(&mut state, last)?;
        }
        ctx.check()?;
        state.index.commit().map_err(text_err)?;
        // A replacement leaves the old segment charged until the next build.
        // Bound this overestimate even when the same subject changes repeatedly.
        state.rebuild_at = state.bytes.saturating_mul(2);
        Ok(state)
    }

    fn append(
        &mut self,
        snap: &Snapshot,
        q: &[Id; 4],
        doc: &mut Option<EntityDocument>,
        private: bool,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        let [s, p, o, g] = *q;
        let Some(oxrdf::Term::NamedNode(pred)) = snap.term(p) else {
            return Ok(());
        };
        let mut fields = self
            .index
            .config()
            .fields_for_predicate(pred.as_str())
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
        // Large bulk changes are cheaper to handle as a fresh GSPO scan.
        if touched.len() > 16_384 {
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
                    self.append(snap, q, &mut doc, false, &mut |_| Ok(()))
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
