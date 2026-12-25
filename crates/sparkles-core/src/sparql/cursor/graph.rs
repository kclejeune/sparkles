//! Bounded graph output over snapshot-owned WHERE batches. Exact CONSTRUCT
//! deduplication is growing, budgeted state. DESCRIBE describes the resources of each
//! WHERE batch that no earlier batch named, so its triples follow the batches. What it
//! has described, returned and visited is growing, budgeted state, and the labels of
//! the linked IRIs come after the last batch.
use super::{
    Buffer, CursorOptions, CursorPlan, CursorStats, CursorStatus, QueryBatch, QueryCursor,
    open_pattern_cursor,
};
use crate::error::{Error, Result};
use crate::sparql::ctx::OwnedCharge;
use crate::sparql::describe::{DescribeOptions, DescribedBatch};
use crate::sparql::progress::{Owner, Progress, Pulled};
use crate::sparql::{QueryKind, QueryOptions, depth};
use crate::store::Snapshot;
use oxrdf::{GraphName, Quad};
use rustc_hash::FxHashSet;
use spargebra::GraphTemplate;
use spargebra::term::TriplePattern;
use std::sync::Arc;
use std::time::Instant;

pub(super) enum Spec {
    Construct {
        template: Vec<TriplePattern>,
        graphs: Vec<GraphTemplate>,
    },
    Describe {
        options: DescribeOptions,
        explicit: bool,
    },
}
impl Spec {
    pub(super) fn from_parsed(
        parsed: &spargebra::Query,
        options: &QueryOptions,
    ) -> Result<Option<Self>> {
        Ok(match parsed {
            spargebra::Query::Construct {
                template,
                graph_templates,
                ..
            } => Some(Self::Construct {
                template: template.clone(),
                graphs: graph_templates.clone(),
            }),
            spargebra::Query::Describe { dataset, .. } => Some(Self::Describe {
                options: options.describe.clone(),
                explicit: dataset.is_some()
                    || !options.default_graph_uris.is_empty()
                    || !options.named_graph_uris.is_empty()
                    || !options.default_graph_extra.is_empty(),
            }),
            _ => None,
        })
    }
    fn kind(&self) -> QueryKind {
        match self {
            Self::Construct { .. } => QueryKind::Construct,
            Self::Describe { .. } => QueryKind::Describe,
        }
    }

    fn retained_bytes(&self) -> u64 {
        fn named_bytes(pattern: &spargebra::term::NamedNodePattern) -> u64 {
            match pattern {
                spargebra::term::NamedNodePattern::NamedNode(n) => n.as_str().len() as u64,
                spargebra::term::NamedNodePattern::Variable(v) => v.as_str().len() as u64,
            }
        }
        fn term_bytes(pattern: &spargebra::term::TermPattern) -> u64 {
            use spargebra::term::TermPattern as T;
            match pattern {
                T::NamedNode(n) => n.as_str().len() as u64,
                T::BlankNode(b) => b.as_str().len() as u64,
                T::Variable(v) => v.as_str().len() as u64,
                T::Literal(l) => (l.value().len() as u64)
                    .saturating_add(l.datatype().as_str().len() as u64)
                    .saturating_add(l.language().map_or(0, |s| s.len() as u64)),
                T::Triple(tp) => {
                    (std::mem::size_of::<TriplePattern>() as u64).saturating_add(triple_bytes(tp))
                }
            }
        }
        fn triple_bytes(tp: &TriplePattern) -> u64 {
            term_bytes(&tp.subject)
                .saturating_add(named_bytes(&tp.predicate))
                .saturating_add(term_bytes(&tp.object))
        }
        match self {
            Self::Construct { template, graphs } => {
                let mut bytes = (template
                    .capacity()
                    .saturating_mul(std::mem::size_of::<TriplePattern>())
                    as u64)
                    .saturating_add(
                        graphs
                            .capacity()
                            .saturating_mul(std::mem::size_of::<GraphTemplate>())
                            as u64,
                    );
                for tp in template {
                    bytes = bytes.saturating_add(triple_bytes(tp));
                }
                for graph in graphs {
                    bytes = bytes
                        .saturating_add(term_bytes(&graph.name))
                        .saturating_add(
                            graph
                                .triples
                                .capacity()
                                .saturating_mul(std::mem::size_of::<TriplePattern>())
                                as u64,
                        );
                    for tp in &graph.triples {
                        bytes = bytes.saturating_add(triple_bytes(tp));
                    }
                }
                bytes
            }
            Self::Describe { .. } => 0,
        }
    }
}

/// Immutable decoded graph terms. Retained batches remain on the query budget
/// after the producer is closed, and do not require a live dataset handle.
pub struct GraphBatch {
    quads: Vec<Quad>,
    payload_bytes: u64,
    depth: usize,
    _charge: OwnedCharge,
}
impl GraphBatch {
    pub fn len(&self) -> usize {
        self.quads.len()
    }
    pub fn is_empty(&self) -> bool {
        self.quads.is_empty()
    }
    pub fn quads(&self) -> &[Quad] {
        &self.quads
    }
}

impl Drop for GraphBatch {
    fn drop(&mut self) {
        depth::with_stack(self.depth, || self.quads.clear());
    }
}

struct Pending {
    quads: std::vec::IntoIter<Quad>,
    _charge: OwnedCharge,
}

/// CONSTRUCT views number repeated solutions before minting their template blanks.
struct ViewBlanks {
    columns: Vec<Option<usize>>,
    counts: rustc_hash::FxHashMap<Vec<crate::id::Id>, i64>,
    charge: OwnedCharge,
}

impl ViewBlanks {
    fn occurrence(
        &mut self,
        ctx: &crate::sparql::ctx::Ctx,
        table: &crate::sparql::table::Table,
        row: usize,
        scratch: &crate::sparql::ctx::Charge<'_>,
    ) -> Result<(Vec<Vec<u8>>, Option<i64>)> {
        use crate::id::{Id, Tag};
        use sparkles_budget::sizes::{table_bytes, table_grown};
        let width = self.columns.len();
        scratch
            .add((width * (std::mem::size_of::<Id>() + std::mem::size_of::<Vec<u8>>())) as u64)?;
        let ids = self
            .columns
            .iter()
            .map(|c| c.map_or(Id::UNDEF, |c| table.cols[c][row]))
            .collect::<Vec<_>>();
        let occurrence;
        if let Some(n) = self.counts.get_mut(&ids) {
            occurrence = *n;
            *n = n
                .checked_add(1)
                .ok_or_else(|| Error::invalid("template multiplicity overflows"))?;
        } else {
            let capacity = self.counts.capacity();
            let grown = table_grown(capacity, self.counts.len(), 1);
            let slot = std::mem::size_of::<(Vec<Id>, i64)>();
            let old = table_bytes(capacity, slot) as u64;
            let new = table_bytes(grown, slot) as u64;
            let bytes = self
                .charge
                .bytes()
                .saturating_add((width * std::mem::size_of::<Id>()) as u64);
            self.charge.resize(if grown == capacity {
                bytes
            } else {
                bytes.saturating_add(new)
            })?;
            self.counts.insert(ids.clone(), 1);
            if grown != capacity {
                self.charge
                    .resize(self.charge.bytes().saturating_sub(old))?;
            }
            occurrence = 0;
        }
        let mut keys = Vec::with_capacity(width);
        for id in ids {
            ctx.check()?;
            let key = match id.tag() {
                Tag::Undef | Tag::Special => Vec::new(),
                _ => {
                    scratch.add(ctx.decoded_bytes(id)?.saturating_mul(2))?;
                    ctx.reserved_batch_term(id)?
                        .map_or_else(Vec::new, |term| crate::id::term_key(&term))
                }
            };
            keys.push(key);
        }
        Ok((keys, (occurrence > 0).then_some(occurrence)))
    }
}

impl Pending {
    fn from_description(
        mut described: DescribedBatch,
        #[cfg(test)] ctx: &crate::sparql::ctx::Ctx,
    ) -> Result<Self> {
        let mut pending_bytes = 128u64;
        for triple in &described.triples {
            pending_bytes = pending_bytes
                .saturating_add(crate::sparql::graph_triple_bytes(triple).saturating_add(256));
        }
        let quad_slots =
            (described.triples.len() as u64).saturating_mul(std::mem::size_of::<Quad>() as u64);
        // Keep the producer's charge while admitting the additional Quad slots.
        let peak = described
            .charge
            .bytes()
            .max(pending_bytes)
            .saturating_add(quad_slots);
        described.charge.resize(peak)?;
        #[cfg(test)]
        ctx.chunk_event("describe-quad-handoff", described.triples.len());
        let pending = described
            .triples
            .into_iter()
            .map(|triple| triple.in_graph(GraphName::DefaultGraph))
            .collect::<Vec<_>>();
        described.charge.resize(pending_bytes)?;
        Ok(Self {
            quads: pending.into_iter(),
            _charge: described.charge,
        })
    }
}

pub struct GraphCursor {
    where_cursor: QueryCursor,
    spec: Spec,
    input: Option<QueryBatch>,
    row: usize,
    map: Vec<Option<usize>>,
    pending: Option<Pending>,
    seen: FxHashSet<crate::sparql::ConstructQuadKey>,
    seen_storage: u64,
    dedup: crate::sparql::ConstructState,
    view_blanks: Option<ViewBlanks>,
    seen_charge: OwnedCharge,
    base_bytes: u64,
    plan: CursorPlan,
    status: CursorStatus,
    failure: Option<String>,
    emitted: u64,
    template_work: usize,
    transform_ms: f64,
    ended: Option<Instant>,
    truncated: bool,
    /// What a DESCRIBE keeps between WHERE batches.
    described: crate::sparql::describe::Streamed,
    /// Whether a DESCRIBE has described its last WHERE batch.
    described_all: bool,
    /// What watches this query.
    progress: Option<Owner>,
}

pub fn graph_cursor(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
) -> Result<GraphCursor> {
    let (where_cursor, spec, _) =
        open_pattern_cursor(snapshot, query, options, cursor, Some(QueryKind::Construct))?;
    from_pattern(
        where_cursor,
        spec.expect("graph query has a graph specification"),
        query.len(),
    )
}

pub(super) fn from_pattern(
    where_cursor: QueryCursor,
    spec: Spec,
    _query_bytes: usize,
) -> Result<GraphCursor> {
    depth::with_stack(where_cursor.depth, || {
        let base_bytes = where_cursor
            ._plan_charge
            .bytes()
            .saturating_mul(2)
            .saturating_add(spec.retained_bytes())
            .saturating_add(where_cursor.ctx.nvars() as u64 * 16 + 4096);
        let seen_charge = OwnedCharge::new(&where_cursor.ctx, base_bytes)?;
        let map = where_cursor.variables.ids.iter().enumerate().fold(
            vec![None; where_cursor.ctx.nvars()],
            |mut map, (column, var)| {
                map[*var as usize] = Some(column);
                map
            },
        );
        let mut plan = where_cursor.plan.clone();
        plan.children = vec![plan.clone()];
        plan.operator.children.clear();
        plan.operator.operator = format!("{:?}", spec.kind()).to_uppercase();
        plan.operator.description.clear();
        plan.operator.columns = vec!["s".into(), "p".into(), "o".into(), "g".into()];
        plan.operator.actual_rows = 0;
        plan.growing_state = true;
        plan.materializes = false;
        plan.full_input_before_output = false;
        plan.reason = matches!(spec, Spec::Describe { .. }).then(|| {
            "DESCRIBE describes the new resources of each batch and keeps what it described under the memory budget".into()
        });
        Ok(GraphCursor {
            where_cursor,
            spec,
            input: None,
            row: 0,
            map,
            pending: None,
            seen: Default::default(),
            seen_storage: 0,
            dedup: crate::sparql::ConstructState::new(),
            view_blanks: None,
            seen_charge,
            base_bytes,
            plan,
            status: CursorStatus::Open,
            failure: None,
            emitted: 0,
            template_work: 0,
            transform_ms: 0.0,
            ended: None,
            truncated: false,
            described: Default::default(),
            described_all: false,
            progress: None,
        })
    })
}
impl GraphCursor {
    /// The same query account that admits the graph batches.
    pub fn output_budget(&self) -> crate::sparql::output::OutputBudget {
        self.where_cursor.output_budget()
    }

    /// Observe graph batch and binding buffer lifetimes as for a SELECT cursor.
    #[doc(hidden)]
    pub fn memory_meter(&self) -> super::MemoryMeter {
        self.where_cursor.memory_meter()
    }

    pub fn kind(&self) -> QueryKind {
        self.spec.kind()
    }
    pub(in crate::sparql) fn named_graphs(&self) -> bool {
        matches!(&self.spec, Spec::Construct { graphs, .. } if crate::sparql::can_name_graph(graphs))
    }

    pub(super) fn for_view(
        where_cursor: QueryCursor,
        mut spec: Spec,
        template_columns: Option<&[String]>,
    ) -> Result<Self> {
        use spargebra::term::TermPattern;
        if let Spec::Construct { template, .. } = &mut spec {
            // The maintained template does not instantiate nested triple patterns.
            template.retain(|t| {
                !matches!(t.subject, TermPattern::Triple(_))
                    && !matches!(t.object, TermPattern::Triple(_))
            });
            template.shrink_to_fit();
        }
        let mut graph = from_pattern(where_cursor, spec, 0)?;
        if let Some(template_columns) = template_columns {
            let charge = OwnedCharge::new(
                &graph.where_cursor.ctx,
                (template_columns.len() * std::mem::size_of::<Option<usize>>()) as u64,
            )?;
            let columns = template_columns
                .iter()
                .map(|name| {
                    graph
                        .where_cursor
                        .variables
                        .names
                        .iter()
                        .position(|v| v == name)
                })
                .collect();
            graph.view_blanks = Some(ViewBlanks {
                columns,
                counts: Default::default(),
                charge,
            });
        }
        Ok(graph)
    }

    pub fn status(&self) -> CursorStatus {
        self.status
    }
    pub fn plan(&self) -> &CursorPlan {
        &self.plan
    }
    pub fn plan_json(&self) -> Result<String> {
        depth::with_stack(self.where_cursor.depth, || {
            serde_json::to_string(&self.plan).map_err(|e| Error::invalid(e.to_string()))
        })
    }
    pub fn cancellation_token(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.where_cursor.cancellation_token()
    }
    /// What query-time reasoning derived for the query (spec F17).
    pub fn reasoning(&self) -> Option<Arc<crate::sparql::reasoning::Applied>> {
        self.where_cursor
            .ctx
            .description
            .as_ref()
            .and_then(|d| d.completed.get())
            .cloned()
            .or_else(|| self.where_cursor.reasoning())
    }
    pub(super) fn read_warning(&self) -> Option<crate::sparql::reasoning::ReadWarning> {
        self.where_cursor.ctx.read_warning
    }
    pub(super) fn ctx(&self) -> &crate::sparql::ctx::Ctx {
        &self.where_cursor.ctx
    }
    /// Whether this cursor's query calls a graph algorithm.
    pub fn uses_algorithms(&self) -> bool {
        self.where_cursor.uses_algorithms()
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.where_cursor.deadline()
    }
    pub fn deadline_pause(&self) -> Arc<std::sync::atomic::AtomicU64> {
        self.where_cursor.deadline_pause()
    }
    pub fn describe_truncated(&self) -> bool {
        self.truncated
    }
    pub fn stats(&self) -> CursorStats {
        let mut stats = self.where_cursor.stats();
        stats.status = self.status;
        stats.emitted_rows = self.emitted;
        stats.error = self.failure.clone();
        stats.describe_truncated = self.truncated;
        stats.timing.exec_ms += self.transform_ms;
        stats.timing.total_ms = self
            .ended
            .unwrap_or_else(Instant::now)
            .duration_since(self.where_cursor.started)
            .as_secs_f64()
            * 1000.0;
        stats
    }
    /// Collect a fresh graph execution. Transfers the owned terms without
    /// cloning them or admitting a second copy of their payload.
    pub fn collect(mut self) -> Result<crate::sparql::QueryResult> {
        use crate::sparql::{ResultParts, graph_vec_room};
        if self.emitted != 0 || matches!(self.status, CursorStatus::Failed | CursorStatus::Stopped)
        {
            return Err(Error::invalid(self.failure.clone().unwrap_or_else(|| {
                "cannot collect a partially consumed or stopped cursor".into()
            })));
        }
        depth::with_stack(self.where_cursor.depth, move || {
            let ctx = self.output_ctx();
            let held = ctx.charge(0)?;
            let mut triples = Vec::new();
            let mut quads = Vec::new();
            // Nothing is handed out before the whole result is, so no batch is reported.
            while let Some(mut batch) = self.advance(self.where_cursor.options.batch_rows)? {
                held.adopt_batch_payload(&mut batch._charge, batch.payload_bytes)?;
                for (index, quad) in batch.quads.drain(..).enumerate() {
                    if index.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    if quad.graph_name == GraphName::DefaultGraph {
                        graph_vec_room(&ctx, &mut &held, &mut triples)?;
                        triples.push(oxrdf::Triple {
                            subject: quad.subject,
                            predicate: quad.predicate,
                            object: quad.object,
                        });
                    } else {
                        graph_vec_room(&ctx, &mut &held, &mut quads)?;
                        quads.push(quad);
                    }
                }
            }
            let stats = self.stats();
            let plan =
                super::consuming_plan_info(&ctx, std::mem::take(&mut self.plan), false, false)?;
            ResultParts {
                kind: self.kind(),
                variables: None,
                table: Default::default(),
                boolean: false,
                triples,
                quads,
                named_graphs: self.named_graphs(),
                plan,
                timing: stats.timing,
                mem_peak_bytes: stats.mem_peak_bytes,
                rows_produced: stats.rows_produced,
                describe_truncated: self.truncated,
                ctx: ctx.clone(),
                _table_credit: None,
                _graph_credit: Some(held.into_output(&ctx)),
            }
            .freeze()
            .map(crate::sparql::QueryResult::published)
        })
    }

    pub fn next_batch(&mut self) -> Result<Option<GraphBatch>> {
        self.next_at_most(self.where_cursor.options.batch_rows)
    }
    pub(crate) fn next_at_most(&mut self, rows: usize) -> Result<Option<GraphBatch>> {
        let batch = self.advance(rows)?;
        if batch.is_some() {
            self.where_cursor.ctx.report_rows(self.emitted);
        }
        Ok(batch)
    }

    fn advance(&mut self, rows: usize) -> Result<Option<GraphBatch>> {
        if self.status != CursorStatus::Open {
            return Ok(None);
        }
        let began = Instant::now();
        let before = self.where_cursor.timing.exec_ms;
        if let Some(progress) = &self.progress {
            progress.0.enter();
        }
        let result = depth::with_stack(self.where_cursor.depth, || self.pull(rows));
        self.transform_ms += (began.elapsed().as_secs_f64() * 1000.0
            - (self.where_cursor.timing.exec_ms - before))
            .max(0.0);
        depth::with_stack(self.where_cursor.depth, || {
            self.plan.children[0] = self.where_cursor.plan.clone()
        });
        if let Some(progress) = &self.progress {
            let batch = result.as_ref().ok().and_then(Option::as_ref);
            let rows = self
                .emitted
                .saturating_add(batch.map_or(0, |b| b.len() as u64));
            progress.0.exit(Pulled {
                rows: usize::try_from(rows).unwrap_or(usize::MAX),
                done: false,
                batch: batch.map(|b| b._charge.bytes()),
                fraction: None,
                kernel: &[],
            });
            progress.0.progress().sent(rows);
        }
        match result {
            Ok(batch) => {
                if let Some(batch) = &batch {
                    self.emitted = self.emitted.saturating_add(batch.len() as u64);
                }
                self.plan.operator.actual_rows = self.emitted.min(i64::MAX as u64) as i64;
                self.plan.operator.time_ms = self.stats().timing.exec_ms;
                self.plan.operator.warnings = self.where_cursor.ctx.warnings();
                if batch.is_none() {
                    self.plan.complete = true;
                    self.finish(CursorStatus::Complete);
                }
                Ok(batch)
            }
            Err(error) => {
                self.failed(&error);
                self.finish(CursorStatus::Failed);
                Err(error)
            }
        }
    }
    fn pull(&mut self, rows: usize) -> Result<Option<GraphBatch>> {
        let ctx = self.where_cursor.ctx.clone();
        ctx.check()?;
        // A description reads the index after the WHERE cursor's pull has ended its own wait.
        let _waiting = ctx.tier_wait();
        let mut quads = Vec::new();
        let mut bytes = 128;
        let mut payload_bytes = 0u64;
        let mut charge = OwnedCharge::new(&ctx, bytes)?;
        while quads.len() < rows.min(self.where_cursor.options.batch_rows)
            && (quads.is_empty() || bytes < self.where_cursor.options.batch_bytes as u64)
        {
            // Every quad changes the charge, so its memory is sampled per batch.
            ctx.check_stop()?;
            if let Some(pending) = &mut self.pending {
                if let Some(quad) = pending.quads.next() {
                    let payload = crate::sparql::graph_quad_bytes(&quad);
                    payload_bytes = payload_bytes.saturating_add(payload);
                    bytes = bytes.saturating_add(payload.saturating_add(256));
                    charge.resize(bytes)?;
                    quads.push(quad);
                    if pending.quads.len() == 0 {
                        self.pending = None;
                    }
                    continue;
                }
                self.pending = None;
            }
            match &self.spec {
                Spec::Describe { options, explicit } => {
                    if self.described_all {
                        break;
                    }
                    let batch = self
                        .where_cursor
                        .pull(self.where_cursor.options.batch_rows)?;
                    let last = batch.is_none();
                    let table = match batch {
                        Some(buffer) => buffer,
                        None => Buffer::new(&ctx, &self.where_cursor.variables.ids, 0)?,
                    };
                    let described = crate::sparql::describe::describe_batch(
                        &ctx,
                        &table.table,
                        options,
                        *explicit,
                        &mut self.described,
                        last,
                    )?;
                    drop(table);
                    self.truncated = self.described.truncated();
                    self.described_all = last || self.truncated;
                    self.pending = Some(Pending::from_description(
                        described,
                        #[cfg(test)]
                        &ctx,
                    )?);
                }
                Spec::Construct { template, graphs } => {
                    if self.input.as_ref().is_none_or(|b| self.row == b.len()) {
                        self.input = None;
                        self.row = 0;
                        self.input = self.where_cursor.next_batch()?;
                    }
                    let Some(batch) = &self.input else { break };
                    // Guard precedes pending values so partial output is destroyed
                    // before credit on every refusal. Incoming terms carry their own
                    // predecode admission through the shared emitter.
                    let mut pending_charge = OwnedCharge::new(&ctx, 0)?;
                    let mut pending = Vec::new();
                    let mut pending_storage = 0u64;
                    let scratch = ctx.charge(0)?;
                    let skolem = self
                        .view_blanks
                        .as_mut()
                        .map(|blanks| {
                            blanks.occurrence(&ctx, batch.owned_table(), self.row, &scratch)
                        })
                        .transpose()?;
                    let mint = |label: &str| -> Result<crate::id::Id> {
                        let _mint_scratch =
                            ctx.charge(crate::id::INLINE_OTHER_DECODE_PEAK_BYTES as u64)?;
                        let (keys, occurrence) = skolem.as_ref().expect("view blank solution");
                        let b = crate::view_contract::skolem("", label, keys, *occurrence);
                        Ok(crate::id::Id::bnode(crate::id::default_bnode_id(&b)))
                    };
                    struct CursorConstructSink<'a> {
                        ctx: &'a crate::sparql::ctx::Ctx,
                        seen: &'a mut FxHashSet<crate::sparql::ConstructQuadKey>,
                        seen_storage: &'a mut u64,
                        pending: &'a mut Vec<Quad>,
                        pending_charge: &'a mut OwnedCharge,
                        pending_storage: &'a mut u64,
                    }
                    impl<'a> crate::sparql::ConstructSink<'a, OwnedCharge> for CursorConstructSink<'_> {
                        #[inline]
                        fn contains_key(&self, key: crate::sparql::ConstructQuadKey) -> bool {
                            self.seen.contains(&key)
                        }
                        fn emit_candidate(
                            &mut self,
                            seen_charge: &mut OwnedCharge,
                            key: crate::sparql::ConstructQuadKey,
                            materialize: &mut crate::sparql::ConstructMaterializer<'a, '_>,
                        ) -> Result<()> {
                            if self.seen.contains(&key) {
                                return Ok(());
                            }
                            self.ctx.check_rows(self.seen.len().saturating_add(1))?;
                            self.ctx.produced(1)?;
                            crate::sparql::graph_set_room(
                                self.ctx,
                                seen_charge,
                                self.seen,
                                self.seen_storage,
                            )?;
                            let (quad, mut incoming) = materialize()?;
                            self.pending_charge.adopt_charge(&mut incoming)?;
                            if self.pending.len() == self.pending.capacity() {
                                let cap = self.pending.capacity().saturating_mul(2).max(4);
                                let storage = cap
                                    .checked_mul(std::mem::size_of::<Quad>())
                                    .and_then(|n| u64::try_from(n).ok())
                                    .ok_or_else(|| self.ctx.memory_exceeded(u64::MAX))?;
                                self.pending_charge.resize(
                                    self.pending_charge
                                        .bytes()
                                        .checked_add(storage)
                                        .ok_or_else(|| self.ctx.memory_exceeded(u64::MAX))?,
                                )?;
                                self.pending
                                    .try_reserve_exact(cap - self.pending.len())
                                    .map_err(|_| self.ctx.memory_exceeded(storage))?;
                                if self.pending.capacity() > cap {
                                    return Err(Error::invalid("pending graph exceeds admission"));
                                }
                                self.pending_charge
                                    .resize(self.pending_charge.bytes() - *self.pending_storage)?;
                                *self.pending_storage = storage;
                            }
                            self.seen.insert(key);
                            self.pending.push(quad);
                            Ok(())
                        }
                    }
                    let mut sink = CursorConstructSink {
                        ctx: &ctx,
                        seen: &mut self.seen,
                        seen_storage: &mut self.seen_storage,
                        pending: &mut pending,
                        pending_charge: &mut pending_charge,
                        pending_storage: &mut pending_storage,
                    };
                    crate::sparql::construct_row(
                        &ctx,
                        batch.owned_table(),
                        &self.map,
                        self.row,
                        template,
                        graphs,
                        skolem
                            .as_ref()
                            .map(|_| &mint as &crate::sparql::BlankMint<'_>),
                        &mut self.dedup,
                        &mut self.seen_charge,
                        &mut self.template_work,
                        &mut sink,
                    )?;
                    self.row += 1;
                    if !pending.is_empty() {
                        self.pending = Some(Pending {
                            quads: pending.into_iter(),
                            _charge: pending_charge,
                        });
                    }
                }
            }
        }
        ctx.check()?;
        if quads.is_empty() {
            Ok(None)
        } else {
            Ok(Some(GraphBatch {
                quads,
                payload_bytes,
                depth: self.where_cursor.depth,
                _charge: charge,
            }))
        }
    }
    /// Report the operators to `progress`, from before their first pull.
    pub(super) fn watch(&mut self, progress: &Arc<Progress>) -> Result<()> {
        let ctx = self.where_cursor.ctx.clone();
        let root = depth::with_stack(self.where_cursor.depth, || progress.plan(&ctx, &self.plan))?;
        if let Some(root) = root {
            self.where_cursor.watch_root(root.child(0));
            self.progress = Some(Owner(root));
        }
        Ok(())
    }
    fn failed(&mut self, error: &Error) {
        self.failure = Some(error.to_string());
        if let Some(progress) = &self.progress {
            progress.0.progress().fail(error);
        }
    }
    fn finish(&mut self, status: CursorStatus) {
        self.status = status;
        self.ended = Some(Instant::now());
        self.where_cursor.close();
        depth::with_stack(self.where_cursor.depth, || {
            self.input = None;
            self.pending = None;
            self.view_blanks = None;
            self.seen.clear();
            self.seen.shrink_to_fit();
            self.seen_storage = 0;
            self.dedup.clear();
            // what a DESCRIBE kept, with its charge; `truncated` stays
            self.described = Default::default();
            self.described_all = true;
        });
        let _ = self.seen_charge.resize(self.base_bytes);
        if let Some(progress) = &self.progress {
            let ctx = &self.where_cursor.ctx;
            depth::with_stack(self.where_cursor.depth, || {
                progress.0.progress().finish(ctx, &self.plan, status);
            });
        }
    }
    pub(crate) fn check(&self) -> Result<()> {
        self.where_cursor.ctx.check()
    }
    pub(in crate::sparql) fn charge(&self, bytes: u64) -> Result<OwnedCharge> {
        OwnedCharge::new(&self.where_cursor.ctx, bytes)
    }
    /// The query context that the output writer charges its buffer to.
    pub(in crate::sparql) fn output_ctx(&self) -> Arc<crate::sparql::ctx::Ctx> {
        self.where_cursor.ctx.clone()
    }
    pub(crate) fn stack_depth(&self) -> usize {
        self.where_cursor.depth
    }
    pub(crate) fn fail_output(&mut self, error: &Error) {
        self.failed(error);
        self.finish(CursorStatus::Failed);
    }
    /// End a cursor that has not reached its end. A [`Progress`] reports the query as
    /// cancelled.
    pub fn close(&mut self) {
        if self.status == CursorStatus::Open {
            self.finish(CursorStatus::Stopped);
        }
    }
    /// [`close`](Self::close) for a consumer that has every statement it asked for.
    pub(in crate::sparql) fn enough(&mut self) {
        if self.status == CursorStatus::Open {
            if let Some(progress) = &self.progress {
                progress.0.progress().satisfied();
            }
            self.close();
        }
    }
}

#[cfg(test)]
#[test]
fn describe_handoff_credits_triples_and_refuses_extra_quad_slots() {
    use crate::io::{RdfFormat, Source};
    use crate::sparql::ctx::Ctx;
    use crate::sparql::describe::{Streamed, describe_batch};
    use crate::sparql::table::Table;
    use crate::store::{Store, StoreOptions};
    use oxrdf::{NamedNode, Term};
    use std::fmt::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    const ROWS: usize = 64;
    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::new();
    for i in 0..ROWS {
        writeln!(ttl, "<urn:s> <urn:p> \"value{i}\" .").unwrap();
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let mut ctx = Ctx::new(store.snapshot());
    ctx.mem_limit = 1 << 20;
    ctx.enable_cursor_accounting().unwrap();
    let subject = ctx
        .snap
        .lookup_term(&Term::NamedNode(NamedNode::new_unchecked("urn:s")))
        .unwrap();
    let mut table = Table::new(vec![0]);
    table.push_row(&[subject]);
    let ctx = ctx.into_shared();

    for refuse in [true, false] {
        let mut state = Streamed::default();
        let described = describe_batch(
            &ctx,
            &table,
            &DescribeOptions::default(),
            false,
            &mut state,
            true,
        )
        .unwrap();
        assert_eq!(described.triples.len(), ROWS);
        let producer_bytes = described.charge.bytes();
        assert!(producer_bytes > 0);
        let state_bytes = ctx.live_bytes() - producer_bytes;
        let pending_bytes = 128
            + described
                .triples
                .iter()
                .map(|triple| crate::sparql::graph_triple_bytes(triple) + 256)
                .sum::<u64>();
        let held_at_conversion =
            producer_bytes.max(pending_bytes) + (ROWS * std::mem::size_of::<Quad>()) as u64;
        let observed = Arc::new(AtomicU64::new(0));
        let output = observed.clone();
        let weak = Arc::downgrade(&ctx);
        *ctx.chunk_hook.lock() = Some(Arc::new(move |stage, count| {
            if stage == "describe-quad-handoff" {
                assert_eq!(count, ROWS);
                output.store(weak.upgrade().unwrap().live_bytes(), Ordering::Relaxed);
            }
        }));
        if refuse {
            let hold = ctx
                .charge(ctx.mem_limit - state_bytes - held_at_conversion + 1)
                .unwrap();
            let live = ctx.live_bytes();
            let Err(err) = Pending::from_description(described, &ctx) else {
                panic!("quad slots must refuse after triple decode");
            };
            assert!(
                matches!(err, Error::BudgetExceeded(b) if b.kind == crate::BudgetKind::Memory && b.requested == ctx.mem_limit + 1)
            );
            assert_eq!(observed.load(Ordering::Relaxed), 0);
            assert_eq!(ctx.live_bytes(), live - producer_bytes);
            drop(hold);
        } else {
            let pending = Pending::from_description(described, &ctx).unwrap();
            assert_eq!(
                observed.load(Ordering::Relaxed),
                state_bytes + held_at_conversion
            );
            assert_eq!(pending.quads.len(), ROWS);
            assert_eq!(ctx.live_bytes(), state_bytes + pending_bytes);
            drop(pending);
            assert_eq!(ctx.live_bytes(), state_bytes);
        }
        *ctx.chunk_hook.lock() = None;
        drop(state);
    }
}
impl Drop for GraphCursor {
    fn drop(&mut self) {
        depth::with_stack(self.where_cursor.depth, || {
            self.close();
            self.spec = Spec::Construct {
                template: Vec::new(),
                graphs: Vec::new(),
            };
            self.plan.children.clear();
            self.plan.operator.children.clear();
        });
    }
}

/// Stream graph terms without collecting the completed result. The RDF formats
/// have no truncation marker and ignore the send limit.
/// Writer failures fuse the cursor and leave partial output.
pub fn write_cursor_graph(
    cursor: &mut GraphCursor,
    format: oxrdfio::RdfFormat,
    output: &mut dyn std::io::Write,
    send: Option<usize>,
    prefixes: &[(String, String)],
) -> Result<CursorStats> {
    let rows = crate::sparql::results::RowCount::new();
    let options = crate::sparql::results::WriteOptions {
        send,
        prefixes,
        ..crate::sparql::results::WriteOptions::new(
            crate::sparql::results::Format::Rdf(format),
            &rows,
        )
    };
    crate::sparql::results::write(
        crate::sparql::results::Source::Graph(cursor),
        options,
        output,
    )
    .map(|s| s.expect("cursor statistics"))
}

#[cfg(test)]
mod construct_id_dedup_tests {
    use super::*;
    use crate::error::BudgetKind;
    use crate::id::Id;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::{QueryOptions, query};
    use crate::store::{Store, StoreOptions};
    use oxrdf::{BlankNode, GraphName, NamedNode, NamedOrBlankNode, Quad, Term, Triple};
    use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};
    use std::collections::{BTreeSet, HashMap, HashSet};
    use std::fmt::Write;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    #[test]
    fn collect_preserves_mixed_graphs_and_retains_only_the_result_credit() {
        let store = Store::in_memory(StoreOptions::default());
        let query_text = "CONSTRUCT { ?s <urn:p> 1 . GRAPH <urn:g> { ?s <urn:p> 2 } }
            WHERE { VALUES ?s { <urn:a> <urn:a> <urn:b> UNDEF } }";
        let open = || {
            graph_cursor(
                store.snapshot(),
                query_text,
                &QueryOptions::default(),
                &CursorOptions {
                    batch_rows: 1,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let cursor = open();
        let meter = cursor.memory_meter();
        let result = super::super::QueryExecution::Graph(Box::new(cursor))
            .collect()
            .unwrap();
        assert_eq!(result.triples().len(), 2);
        assert_eq!(result.quads().len(), 2);
        let clone = result.clone();
        drop(result);
        let retained = meter.live_bytes();
        drop(clone);
        assert!(meter.live_bytes() < retained);
        let mut cursor = open();
        assert!(cursor.next_batch().unwrap().is_some());
        assert!(cursor.collect().is_err());
        let mut cursor = open();
        cursor.close();
        assert!(cursor.collect().is_err());
    }

    /// Naive reference CONSTRUCT evaluator: executes the WHERE pattern via SELECT *,
    /// instantiates every template pattern per row with fresh row-scoped blank nodes,
    /// and deduplicates full owned `oxrdf::Quad` values.
    fn reference_construct(snap: Arc<Snapshot>, query_text: &str) -> HashSet<Quad> {
        let parsed = crate::sparql::parse_query(query_text, None, &[]).unwrap();
        let spargebra::Query::Construct {
            template,
            graph_templates,
            ..
        } = parsed
        else {
            panic!("expected CONSTRUCT query");
        };
        let where_idx = query_text
            .find("WHERE")
            .expect("test CONSTRUCT query has explicit WHERE");
        let select_query = format!(
            "{}SELECT * {}",
            query_text[..query_text.find("CONSTRUCT").unwrap()].to_owned(),
            &query_text[where_idx..]
        );
        let rows = query(snap, &select_query, &QueryOptions::default()).unwrap();
        let vars = rows.variables().to_vec();

        fn eval_term(
            tp: &TermPattern,
            row: &[Option<Term>],
            vars: &[String],
            bnodes: &mut HashMap<String, BlankNode>,
            next_bnode: &mut usize,
        ) -> Option<Term> {
            match tp {
                TermPattern::Variable(v) => {
                    let pos = vars.iter().position(|name| name == v.as_str())?;
                    row[pos].clone()
                }
                TermPattern::NamedNode(n) => Some(Term::NamedNode(n.clone())),
                TermPattern::Literal(l) => Some(Term::Literal(l.clone())),
                TermPattern::BlankNode(b) => {
                    let node = bnodes
                        .entry(b.as_str().to_owned())
                        .or_insert_with(|| {
                            let id = *next_bnode;
                            *next_bnode += 1;
                            BlankNode::new_unchecked(format!("refb{id}"))
                        })
                        .clone();
                    Some(Term::BlankNode(node))
                }
                TermPattern::Triple(inner) => eval_triple(inner, row, vars, bnodes, next_bnode)
                    .map(|t| Term::Triple(Box::new(t))),
            }
        }

        fn eval_triple(
            tp: &TriplePattern,
            row: &[Option<Term>],
            vars: &[String],
            bnodes: &mut HashMap<String, BlankNode>,
            next_bnode: &mut usize,
        ) -> Option<Triple> {
            let s = eval_term(&tp.subject, row, vars, bnodes, next_bnode)?;
            let p = match &tp.predicate {
                NamedNodePattern::NamedNode(n) => Some(n.clone()),
                NamedNodePattern::Variable(v) => {
                    let pos = vars.iter().position(|name| name == v.as_str())?;
                    match row[pos].clone()? {
                        Term::NamedNode(n) => Some(n),
                        _ => None,
                    }
                }
            }?;
            let o = eval_term(&tp.object, row, vars, bnodes, next_bnode)?;
            let subject = match s {
                Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
                _ => return None,
            };
            Some(Triple::new(subject, p, o))
        }

        let mut out = HashSet::new();
        let mut next_bnode = 0usize;
        for row_idx in 0..rows.len() {
            let decoded = rows.row(row_idx).unwrap();
            let row = decoded.values();
            let mut bnodes = HashMap::new();
            for tp in &template {
                if let Some(tr) = eval_triple(tp, row, &vars, &mut bnodes, &mut next_bnode) {
                    out.insert(tr.in_graph(GraphName::DefaultGraph));
                }
            }
            for gt in &graph_templates {
                let gname = match eval_term(&gt.name, row, &vars, &mut bnodes, &mut next_bnode) {
                    Some(Term::NamedNode(n))
                        if n.as_str() == crate::sparql::ctx::DEFAULT_GRAPH_IRI
                            || n.as_str() == crate::sparql::ctx::DEFAULT_GRAPH_NODE_IRI =>
                    {
                        GraphName::DefaultGraph
                    }
                    Some(Term::NamedNode(n)) => GraphName::NamedNode(n),
                    Some(Term::BlankNode(b)) => GraphName::BlankNode(b),
                    _ => continue,
                };
                for tp in &gt.triples {
                    if let Some(tr) = eval_triple(tp, row, &vars, &mut bnodes, &mut next_bnode) {
                        out.insert(tr.in_graph(gname.clone()));
                    }
                }
            }
        }
        out
    }

    fn eager_quads(snap: Arc<Snapshot>, query_text: &str, opts: &QueryOptions) -> Vec<Quad> {
        let res = query(snap, query_text, opts).unwrap();
        let mut out: Vec<Quad> = res
            .triples()
            .iter()
            .cloned()
            .map(|t| t.in_graph(GraphName::DefaultGraph))
            .collect();
        out.extend(res.quads().iter().cloned());
        out
    }

    fn cursor_quads(
        snap: Arc<Snapshot>,
        query_text: &str,
        opts: &QueryOptions,
        batch_rows: usize,
    ) -> Vec<Quad> {
        let mut cursor = graph_cursor(
            snap,
            query_text,
            opts,
            &CursorOptions {
                batch_rows,
                ..Default::default()
            },
        )
        .unwrap();
        let mut out = Vec::new();
        while let Some(batch) = cursor.next_batch().unwrap() {
            assert!(batch.len() <= batch_rows);
            out.extend(batch.quads().iter().cloned());
        }
        assert_eq!(cursor.status(), CursorStatus::Complete);
        out
    }

    fn assert_matches_reference(snap: Arc<Snapshot>, query_text: &str) {
        let expected: BTreeSet<String> = reference_construct(snap.clone(), query_text)
            .into_iter()
            .map(|q| q.to_string())
            .collect();
        let eager = eager_quads(snap.clone(), query_text, &QueryOptions::default());
        assert_eq!(
            eager.len(),
            expected.len(),
            "eager emitted duplicates or missed quads for:\n{query_text}"
        );
        let eager_set: BTreeSet<String> = eager.into_iter().map(|q| q.to_string()).collect();
        assert_eq!(eager_set, expected, "eager mismatch for:\n{query_text}");
        for batch_rows in [1, 3, 17, 4096] {
            let streamed = cursor_quads(
                snap.clone(),
                query_text,
                &QueryOptions::default(),
                batch_rows,
            );
            assert_eq!(
                streamed.len(),
                expected.len(),
                "cursor(batch_rows={batch_rows}) emitted duplicates or missed quads for:\n{query_text}"
            );
            let streamed_set: BTreeSet<String> =
                streamed.into_iter().map(|q| q.to_string()).collect();
            assert_eq!(
                streamed_set, expected,
                "cursor(batch_rows={batch_rows}) mismatch for:\n{query_text}"
            );
        }
    }

    #[test]
    fn describe_dedup_and_truncation_span_resource_batches() {
        use crate::sparql::describe::{DescribeMode, StoredHandler};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:a> <urn:p> 1, 2 . <urn:b> <urn:p> 3, 4 .".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let handler = Arc::new(
            StoredHandler::new(
                "query:copy".into(),
                crate::sparql::parse_query(
                    "CONSTRUCT { ?resource <urn:copy> ?o } WHERE { ?resource <urn:p> ?o }",
                    None,
                    &[],
                )
                .unwrap(),
            )
            .unwrap(),
        );
        let q = "DESCRIBE ?s WHERE { VALUES ?s { <urn:a> <urn:b> <urn:a> } }";
        for mode in DescribeMode::ALL
            .into_iter()
            .chain([DescribeMode::parse("query:copy").unwrap()])
        {
            for limit in [None, Some(3)] {
                let mut opts = QueryOptions {
                    no_cache: true,
                    ..Default::default()
                };
                if matches!(mode, DescribeMode::Query(_)) {
                    opts.describe_handler = Some(handler.clone());
                }
                opts.describe.mode = mode.clone();
                opts.describe.max_triples = limit;
                let eager = query(store.snapshot(), q, &opts).unwrap();
                let expected = eager
                    .triples()
                    .iter()
                    .cloned()
                    .map(|t| t.in_graph(GraphName::DefaultGraph))
                    .collect::<HashSet<_>>();
                assert_eq!(expected.len(), limit.unwrap_or(4) as usize);
                assert_eq!(eager.describe_truncated, limit.is_some());
                for batch_rows in [1, 3] {
                    let options = CursorOptions {
                        batch_rows,
                        ..Default::default()
                    };
                    let mut cursor = graph_cursor(store.snapshot(), q, &opts, &options).unwrap();
                    let mut got = HashSet::new();
                    while let Some(batch) = cursor.next_batch().unwrap() {
                        for quad in batch.quads() {
                            assert!(got.insert(quad.clone()), "duplicate {quad}");
                        }
                    }
                    assert_eq!(got, expected);
                    assert_eq!(cursor.describe_truncated(), eager.describe_truncated);
                    assert_eq!(cursor.status(), CursorStatus::Complete);
                }
            }
        }
    }

    #[test]
    fn construct_differential_triples_quads_invalid_and_local_terms() {
        let store = Store::in_memory(StoreOptions::default());
        let mut trig = String::new();
        for i in 0..8 {
            writeln!(trig, "<urn:s{i}> <urn:p> \"val{i}\" .").unwrap();
            writeln!(trig, "<urn:s{i}> <urn:tag> <urn:tag{}> .", i % 2).unwrap();
            writeln!(
                trig,
                "<urn:g{}> {{ <urn:s{i}> <urn:gp> \"gval{}\" . }}",
                i % 2,
                i % 3
            )
            .unwrap();
        }
        store
            .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
            .unwrap();
        // Add delta triples as well so both Vocab and Delta IDs participate.
        let mut txn = store.write();
        let ds = txn
            .intern(&NamedNode::new_unchecked("urn:delta_s").into())
            .unwrap();
        let dp = txn
            .intern(&NamedNode::new_unchecked("urn:p").into())
            .unwrap();
        let do_ = txn
            .intern(&oxrdf::Literal::new_simple_literal("delta_val").into())
            .unwrap();
        let dg = txn
            .intern(&NamedNode::new_unchecked("urn:delta_g").into())
            .unwrap();
        txn.insert([ds, dp, do_, Id::DEFAULT_GRAPH]).unwrap();
        txn.insert([ds, dp, do_, dg]).unwrap();
        txn.commit().unwrap();

        let queries = [
            // Duplicate-heavy cross-join emitting default + named + default-graph-IRI quads.
            "CONSTRUCT {
                ?t <urn:out> \"const_val\" .
                GRAPH <urn:x-arq:DefaultGraph> { ?t <urn:out> \"const_val\" }
                GRAPH <urn:x-arq:DefaultGraphNode> { ?t <urn:out> \"const_val\" }
                GRAPH <urn:g0> { ?t <urn:out> ?v }
                GRAPH ?g { ?t <urn:out> ?v }
            } WHERE {
                ?s <urn:tag> ?t .
                ?s2 <urn:p> ?v .
                GRAPH ?g { ?gs <urn:gp> ?go }
            }",
            // Local default-graph IRI via BIND(IRI(...)) deduplicating with default-graph template,
            // plus <urn:x-arq:DefaultGraph> as an ordinary object term.
            "CONSTRUCT {
                ?s <urn:is> <urn:x-arq:DefaultGraph> .
                GRAPH ?dg { ?s <urn:is> <urn:x-arq:DefaultGraph> }
            } WHERE {
                VALUES (?s ?iri) {
                    (<urn:s0> \"urn:x-arq:DefaultGraph\")
                    (<urn:s0> \"urn:x-arq:DefaultGraphNode\")
                    (<urn:s0> \"urn:other_graph\")
                    (<urn:s1> \"urn:x-arq:DefaultGraph\")
                }
                BIND(IRI(?iri) AS ?dg)
            }",
            // Query-local terms (Tag::Local) matching non-store template constants in both orders
            // across batch boundaries.
            "CONSTRUCT {
                <urn:local_test> <urn:pred_not_in_store> \"pre_1\" .
                <urn:local_test> ?dynp ?dynl .
                GRAPH <urn:dyn_g_1> { <urn:local_test> <urn:k> \"pre_1\" }
                GRAPH ?dyng { <urn:local_test> <urn:k> ?dynl }
            } WHERE {
                VALUES ?n { 0 1 1 2 1 }
                BIND(CONCAT(\"pre_\", STR(?n)) AS ?dynl)
                BIND(IF(?n = 1, <urn:pred_not_in_store>, IRI(CONCAT(\"urn:p:\", STR(?n)))) AS ?dynp)
                BIND(IRI(CONCAT(\"urn:dyn_g_\", STR(?n))) AS ?dyng)
            }",
            // Invalid templates (literal subject, unbound vars, bnode/literal predicate, literal graph)
            // interleaved with valid duplicates.
            "CONSTRUCT {
                ?s ?p ?o .
                \"bad_subj\" <urn:p> ?o .
                GRAPH ?g { ?s ?p ?o }
            } WHERE {
                VALUES (?g ?s ?p ?o) {
                    (<urn:g0> <urn:a> <urn:p> 1)
                    (<urn:g0> <urn:a> <urn:p> 1)
                    (<urn:g0> \"lit_s\" <urn:p> 2)
                    (<urn:g0> <urn:a> \"lit_p\" 3)
                    (<urn:g0> UNDEF <urn:p> 4)
                    (<urn:g0> <urn:a> UNDEF 5)
                    (<urn:g0> <urn:a> <urn:p> UNDEF)
                    (\"lit_g\" <urn:a> <urn:p> 6)
                    (UNDEF <urn:a> <urn:p> 7)
                    (<urn:delta_g> <urn:delta_s> <urn:p> \"delta_val\")
                }
            }",
            // sameTerm preservation: canonical vs non-canonical numeric/language literals must stay distinct
            // while true sameTerm duplicates collapse.
            "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
            CONSTRUCT {
                <urn:s> <urn:num> ?v .
                <urn:s> <urn:num> 1 .
                <urn:s> <urn:num> \"+1\"^^xsd:integer .
                <urn:s> <urn:txt> ?t .
                <urn:s> <urn:txt> \"hi\"@en .
            } WHERE {
                VALUES (?v ?t) {
                    (1 \"hi\")
                    (\"1\"^^xsd:integer \"hi\"@en)
                    (\"+1\"^^xsd:integer \"hi\"@en)
                    (\"01\"^^xsd:integer \"hi\"@en--ltr)
                    (\"1.0\"^^xsd:decimal \"hi\")
                    (\"1.00\"^^xsd:decimal \"hi\"@en--ltr)
                    (\"0.0\"^^xsd:double \"hi\")
                    (\"-0.0\"^^xsd:double \"hi\")
                    (1 \"hi\"@en)
                }
            }",
        ];

        for q in queries {
            assert_matches_reference(store.snapshot(), q);
        }
    }

    #[test]
    fn construct_differential_blank_nodes_scoped_per_solution_and_shared_across_templates() {
        let store = Store::in_memory(StoreOptions::default());
        // Template shares _:b across default graph, named graph, GRAPH _:b, and nested triple term,
        // and repeats `_:b <urn:a> ?x` twice in the same solution (must dedup within the row,
        // while remaining distinct across all 4 solution rows including duplicate ?x = 1).
        let q = "CONSTRUCT {
            _:b <urn:a> ?x .
            _:b <urn:a> ?x .
            _:b <urn:c> <<( _:b <urn:inner> ?x )>> .
            GRAPH <urn:g> { _:b <urn:in_g> ?x }
            GRAPH _:b { <urn:host> <urn:has> ?x }
        } WHERE {
            VALUES ?x { 1 1 2 1 }
        }";

        let check_shape = |quads: &[Quad], label: &str| {
            // 4 rows * 4 unique quads per row = 16 quads total.
            assert_eq!(quads.len(), 16, "{label}: expected 16 quads");
            let mut per_bnode: HashMap<String, Vec<String>> = HashMap::new();
            for quad in quads {
                let bnode_id = match (&quad.graph_name, &quad.subject) {
                    (GraphName::BlankNode(b), _) => b.as_str().to_owned(),
                    (_, NamedOrBlankNode::BlankNode(b)) => b.as_str().to_owned(),
                    _ => panic!("{label}: expected blank node in quad {quad}"),
                };
                if let Term::Triple(inner) = &quad.object {
                    assert_eq!(
                        inner.subject.to_string(),
                        format!("_:{bnode_id}"),
                        "{label}: nested triple blank node must match outer row blank node"
                    );
                }
                per_bnode
                    .entry(bnode_id)
                    .or_default()
                    .push(quad.predicate.as_str().to_owned());
            }
            assert_eq!(
                per_bnode.len(),
                4,
                "{label}: each of the 4 solutions must mint a distinct blank node"
            );
            for mut preds in per_bnode.into_values() {
                preds.sort();
                assert_eq!(
                    preds,
                    vec!["urn:a", "urn:c", "urn:has", "urn:in_g"],
                    "{label}: row blank node must be shared across all 4 template sites"
                );
            }
        };

        let eager = eager_quads(store.snapshot(), q, &QueryOptions::default());
        check_shape(&eager, "eager");
        for batch_rows in [1, 2, 5, 64] {
            let streamed = cursor_quads(store.snapshot(), q, &QueryOptions::default(), batch_rows);
            check_shape(&streamed, &format!("cursor(batch_rows={batch_rows})"));
        }
    }

    #[test]
    fn construct_differential_rdf12_nested_triple_terms() {
        let store = Store::in_memory(StoreOptions::default());
        // Populate both stored Vocab/Delta triple terms and ordinary triples.
        let mut txn = store.write();
        let s1 = txn
            .intern(&NamedNode::new_unchecked("urn:s1").into())
            .unwrap();
        let s2 = txn
            .intern(&NamedNode::new_unchecked("urn:s2").into())
            .unwrap();
        let p = txn
            .intern(&NamedNode::new_unchecked("urn:p").into())
            .unwrap();
        let has_t = txn
            .intern(&NamedNode::new_unchecked("urn:has_t").into())
            .unwrap();
        let t1 = txn
            .intern(&Term::Triple(Box::new(Triple::new(
                NamedNode::new_unchecked("urn:s1"),
                NamedNode::new_unchecked("urn:p"),
                oxrdf::Literal::from(1i64),
            ))))
            .unwrap();
        let t2 = txn
            .intern(&Term::Triple(Box::new(Triple::new(
                NamedNode::new_unchecked("urn:s2"),
                NamedNode::new_unchecked("urn:p"),
                oxrdf::Literal::new_simple_literal("stored_lit"),
            ))))
            .unwrap();
        let t_deep = txn
            .intern(&Term::Triple(Box::new(Triple::new(
                NamedNode::new_unchecked("urn:outer"),
                NamedNode::new_unchecked("urn:wraps"),
                Term::Triple(Box::new(Triple::new(
                    NamedNode::new_unchecked("urn:s2"),
                    NamedNode::new_unchecked("urn:p"),
                    oxrdf::Literal::new_simple_literal("deep_only_lit"),
                ))),
            ))))
            .unwrap();
        txn.insert([s1, has_t, t1, Id::DEFAULT_GRAPH]).unwrap();
        txn.insert([s2, has_t, t2, Id::DEFAULT_GRAPH]).unwrap();
        txn.insert([s2, has_t, t_deep, Id::DEFAULT_GRAPH]).unwrap();
        txn.insert([s1, p, Id::from_i64(1).unwrap(), Id::DEFAULT_GRAPH])
            .unwrap();
        txn.commit().unwrap();

        let queries = [
            // Stored triple term ?t (including 2-level nested triple whose inner literal/triple are
            // not standalone in the store) deduplicating with template <<( ?ts ?tp ?to )>>.
            "CONSTRUCT {
                <urn:box> <urn:item> ?t .
                <urn:box> <urn:item> <<( ?ts ?tp ?to )>> .
                <urn:box> <urn:item> <<( <urn:outer> <urn:wraps> <<( <urn:s2> <urn:p> \"deep_only_lit\" )>> )>> .
                ?t <urn:invalid_subj> 1 .
            } WHERE {
                ?x <urn:has_t> ?t .
                VALUES ?dup { 1 2 3 4 }
                BIND(SUBJECT(?t) AS ?ts)
                BIND(PREDICATE(?t) AS ?tp)
                BIND(OBJECT(?t) AS ?to)
            }",
            // Reverse order: template <<( ... )>> first, then stored/local variable ?t!
            "CONSTRUCT {
                <urn:box> <urn:item> <<( ?s <urn:p> ?o )>> .
                <urn:box> <urn:item> ?t .
                <urn:box> <urn:deep> <<( <urn:outer> <urn:wraps> <<( ?s <urn:p> ?o )>> )>> .
                <urn:box> <urn:bad> <<( ?bad_s <urn:p> ?o )>> .
            } WHERE {
                VALUES (?s ?o ?bad_s) {
                    (<urn:s1> 1 \"not_a_subject\")
                    (<urn:s1> 1 UNDEF)
                    (<urn:s2> \"stored_lit\" <urn:ok_s>)
                    (<urn:s2> \"stored_lit\" <urn:ok_s>)
                    (<urn:new_s> \"new_local_lit\" <urn:ok_s>)
                    (<urn:new_s> \"new_local_lit\" <urn:ok_s>)
                }
                BIND(TRIPLE(?s, <urn:p>, ?o) AS ?t)
            }",
            // Local triple created in later rows matching template triple created in earlier rows
            // (and vice versa across batch_rows = 1).
            "CONSTRUCT {
                <urn:r> <urn:v> <<( <urn:ls> <urn:lp> \"local_const\" )>> .
                <urn:r> <urn:v> ?lt .
            } WHERE {
                VALUES ?k { 1 2 1 2 }
                BIND(IF(?k = 2, TRIPLE(<urn:ls>, <urn:lp>, CONCAT(\"local_\", \"const\")), ?unbound) AS ?lt)
            }",
        ];

        for q in queries {
            assert_matches_reference(store.snapshot(), q);
        }
    }

    #[test]
    fn construct_decode_work_scales_with_unique_triples_not_duplicate_instantiations() {
        use crate::algo::memory::probe;

        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::new();
        for i in 0..4 {
            writeln!(
                ttl,
                "<urn:u{i}> <urn:val> \"{}\" .",
                format!("payload_{i}_").repeat(32)
            )
            .unwrap();
        }
        for d in 0..200 {
            writeln!(ttl, "<urn:dup{d}> <urn:group> <urn:u{}> .", d % 4).unwrap();
            writeln!(ttl, "<urn:dup{d}> <urn:rank> {d} .").unwrap();
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        let measure = |q: &str, streaming: bool| -> (usize, usize, usize) {
            let decodes = Arc::new(AtomicUsize::new(0));
            let literals = Arc::new(AtomicUsize::new(0));
            let d = decodes.clone();
            let l = literals.clone();
            let hook = probe::install(
                move |point| match point {
                    probe::Point::Allocation("construct-decode", 1) => {
                        d.fetch_add(1, Ordering::Relaxed);
                    }
                    probe::Point::Allocation("construct-literal", 1) => {
                        l.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {}
                },
                None,
            );
            let emitted = if streaming {
                cursor_quads(store.snapshot(), q, &QueryOptions::default(), 1).len()
            } else {
                eager_quads(store.snapshot(), q, &QueryOptions::default()).len()
            };
            drop(hook);
            (
                emitted,
                decodes.load(Ordering::Relaxed),
                literals.load(Ordering::Relaxed),
            )
        };

        let make_queries = |limit: usize| {
            [
                // 4 unique default-graph triples (2 variable slots + 1 literal template = 8 decodes, 4 literals)
                format!(
                    "CONSTRUCT {{ ?u <urn:copy> ?v . ?u <urn:lbl> \"fixed_label\" }}
                     WHERE {{ ?d <urn:group> ?u . ?d <urn:rank> ?r . ?u <urn:val> ?v . FILTER(?r < {limit}) }}"
                ),
                // 4 unique named-graph quads (3 variable slots: ?g, ?u, ?v -> 12 decodes)
                format!(
                    "CONSTRUCT {{ GRAPH ?u {{ ?u <urn:copy> ?v }} }}
                     WHERE {{ ?d <urn:group> ?u . ?d <urn:rank> ?r . ?u <urn:val> ?v . FILTER(?r < {limit}) }}"
                ),
                // 4 unique nested RDF 1.2 triple terms (2 variable slots per unique triple -> 8 decodes)
                format!(
                    "CONSTRUCT {{ <urn:meta> <urn:about> <<( ?u <urn:copy> ?v )>> }}
                     WHERE {{ ?d <urn:group> ?u . ?d <urn:rank> ?r . ?u <urn:val> ?v . FILTER(?r < {limit}) }}"
                ),
            ]
        };

        let small = make_queries(12);
        let large = make_queries(200);
        for ((q_small, q_large), expected_emitted) in
            small.iter().zip(large.iter()).zip([8usize, 4, 4])
        {
            for streaming in [false, true] {
                let (e_small, d_small, l_small) = measure(q_small, streaming);
                let (e_large, d_large, l_large) = measure(q_large, streaming);
                assert_eq!(e_small, expected_emitted);
                assert_eq!(e_large, expected_emitted);
                assert_eq!(
                    d_large, d_small,
                    "decode count must scale with unique triples, not duplicates (streaming={streaming}): {q_large}"
                );
                assert_eq!(
                    l_large, l_small,
                    "template literal count must scale with unique triples (streaming={streaming}): {q_large}"
                );
                assert!(
                    d_large <= 16,
                    "expected at most 16 decodes for 4 unique items across 200 duplicate rows, got {d_large}"
                );
            }
        }
    }

    #[test]
    fn construct_tight_memory_budget_duplicate_heavy_and_cancellation() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::new();
        let big = "z".repeat(12 << 10);
        for i in 0..3 {
            writeln!(ttl, "<urn:u{i}> <urn:big> \"{big}{i}\" .").unwrap();
        }
        for d in 0..150 {
            writeln!(ttl, "<urn:d{d}> <urn:ref> <urn:u{}> .", d % 3).unwrap();
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        // 150 rows -> only 3 unique 12 KiB triples (~36 KiB retained + ~100 KiB single-decode envelope).
        // Fits comfortably in 256 KiB because duplicates never decode or copy strings!
        let q = "CONSTRUCT { ?u <urn:out> ?v } WHERE { ?d <urn:ref> ?u . ?u <urn:big> ?v }";
        let tight = QueryOptions {
            max_memory_bytes: Some(256 << 10),
            ..Default::default()
        };
        let eager = query(store.snapshot(), q, &tight).unwrap();
        assert_eq!(eager.triples().len(), 3);
        let eager_ctx = eager.test_context().clone();
        drop(eager);
        assert_eq!(eager_ctx.live_bytes(), 0);

        let mut cursor = graph_cursor(
            store.snapshot(),
            q,
            &tight,
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let cursor_ctx = cursor.output_ctx();
        let mut count = 0;
        while let Some(batch) = cursor.next_batch().unwrap() {
            count += batch.len();
        }
        assert_eq!(count, 3);
        drop(cursor);
        assert_eq!(cursor_ctx.live_bytes(), 0);

        // Exact set-resize admission boundary: open succeeds, emits batches until `seen` is full
        // while unread WHERE input stays live, then refuses specifically at `seen`'s table resize
        // admission BEFORE allocating or decoding, fuses cursor, and releases charges on `finish`
        // while the cursor is still alive.
        let unique_q = "CONSTRUCT { ?d <urn:out> ?d } WHERE { ?d <urn:ref> ?u }";
        let limit = 1 << 20;
        let mut cursor = graph_cursor(
            store.snapshot(),
            unique_q,
            &QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            },
            &CursorOptions {
                batch_rows: 32,
                ..Default::default()
            },
        )
        .unwrap();
        let ctx = cursor.output_ctx();
        let mut emitted = 0usize;
        while cursor.seen.is_empty() || cursor.seen.len() < cursor.seen.capacity() {
            let batch = cursor
                .next_at_most(1)
                .unwrap()
                .expect("must emit before seen resize boundary");
            emitted += batch.len();
        }
        assert!(emitted >= 1, "must emit at least one batch before refusal");
        assert!(
            cursor.input.as_ref().is_some_and(|b| cursor.row < b.len()),
            "unread WHERE input must stay live at the seen resize boundary"
        );
        let full_cap = cursor.seen.capacity();
        let full_len = cursor.seen.len();
        assert_eq!(full_len, full_cap);
        assert!(cursor.seen_storage > 0);
        assert!(cursor.seen_charge.bytes() > cursor.base_bytes);
        // Next resize of `seen` needs the replacement table allocation (ConstructQuadKey buckets).
        let next_buckets = if full_cap + 1 < 8 {
            8usize
        } else {
            ((full_cap + 1) * 8 / 7).next_power_of_two()
        };
        let next_table_bytes = (next_buckets
            * std::mem::size_of::<crate::sparql::ConstructQuadKey>())
        .next_multiple_of(16)
            + next_buckets
            + 16;
        // Leave enough room for `pull`'s 128-byte batch guard, but 1 byte shy of `seen`'s resize!
        let remaining_allowed = 128 + (next_table_bytes as u64) - 1;
        let hold_bytes = limit
            .checked_sub(ctx.live_bytes())
            .and_then(|avail| avail.checked_sub(remaining_allowed))
            .expect("headroom for boundary hold");
        let hold = ctx.charge(hold_bytes).unwrap();
        let live_before_refusal = ctx.live_bytes();
        let decode_hits = Arc::new(AtomicUsize::new(0));
        let observed_decode = decode_hits.clone();
        let decode_hook = crate::algo::memory::probe::install(
            move |point| {
                if let crate::algo::memory::probe::Point::Allocation("construct-decode", 1) = point
                {
                    observed_decode.fetch_add(1, Ordering::Relaxed);
                }
            },
            None,
        );
        let err = cursor
            .next_at_most(1)
            .err()
            .expect("seen resize past budget must refuse");
        drop(decode_hook);
        assert_eq!(
            decode_hits.load(Ordering::Relaxed),
            0,
            "refusal must occur at seen-set admission before decoding candidate terms"
        );
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(b)
                    if b.kind == BudgetKind::Memory
                        && b.limit == limit
                        && b.requested == limit + 1
            ),
            "expected exact 1-byte-over Memory budget refusal from seen-set admission, got {err:?}"
        );
        assert_eq!(cursor.status(), CursorStatus::Failed);
        assert_eq!(cursor.seen.len(), 0, "finish must clear seen on failure");
        assert_eq!(cursor.seen_storage, 0, "finish must reset seen_storage");
        assert!(cursor.input.is_none(), "finish must drop live WHERE input");
        assert_eq!(
            cursor.seen_charge.bytes(),
            cursor.base_bytes,
            "finish must release seen_charge back to base_bytes while cursor is still alive"
        );
        assert!(
            ctx.live_bytes() < live_before_refusal,
            "finish must release live bytes while cursor is still alive"
        );
        assert!(cursor.next_batch().unwrap().is_none());
        drop(hold);
        drop(cursor);
        assert_eq!(ctx.live_bytes(), 0);

        // Cancellation mid-stream returns Error::Cancelled and leaves 0 live bytes.
        let cancel = Arc::new(AtomicBool::new(false));
        let mut cursor = graph_cursor(
            store.snapshot(),
            q,
            &QueryOptions {
                cancel: Some(cancel.clone()),
                ..Default::default()
            },
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let ctx = cursor.output_ctx();
        assert_eq!(cursor.next_batch().unwrap().unwrap().len(), 1);
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(cursor.next_batch(), Err(Error::Cancelled)));
        assert_eq!(cursor.status(), CursorStatus::Failed);
        drop(cursor);
        assert_eq!(ctx.live_bytes(), 0);

        // Expired deadline returns Error::Timeout and leaves 0 live bytes.
        let mut cursor = graph_cursor(
            store.snapshot(),
            q,
            &QueryOptions {
                deadline: Some(Instant::now() - Duration::from_secs(1)),
                ..Default::default()
            },
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap_or_else(|err| {
            assert!(matches!(err, Error::Timeout), "expected timeout, got {err}");
            // Also verify cursor opened with a live deadline that expires before pull.
            graph_cursor(
                store.snapshot(),
                q,
                &QueryOptions {
                    deadline: Some(Instant::now() + Duration::from_millis(5)),
                    ..Default::default()
                },
                &CursorOptions {
                    batch_rows: 1,
                    ..Default::default()
                },
            )
            .unwrap()
        });
        let ctx = cursor.output_ctx();
        if cursor.deadline().is_some_and(|d| Instant::now() < d) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(cursor.next_batch(), Err(Error::Timeout)));
        assert_eq!(cursor.status(), CursorStatus::Failed);
        drop(cursor);
        assert_eq!(ctx.live_bytes(), 0);
    }

    #[test]
    fn construct_dict_and_inline_literals_dedup_identically() {
        use crate::id::Tag;
        use oxrdf::vocab::xsd;

        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let s = txn
            .intern(&NamedNode::new_unchecked("urn:s").into())
            .unwrap();
        let p = txn
            .intern(&NamedNode::new_unchecked("urn:p").into())
            .unwrap();
        let p_lex = txn
            .intern(&NamedNode::new_unchecked("urn:p_lex").into())
            .unwrap();
        let raw_one_key = crate::id::term_key(&Term::Literal(oxrdf::Literal::new_typed_literal(
            "1",
            xsd::INTEGER,
        )));
        let dict_one = txn.intern_key(&raw_one_key).unwrap();
        assert_eq!(dict_one.tag(), Tag::Delta);
        let plus_one_key = crate::id::term_key(&Term::Literal(oxrdf::Literal::new_typed_literal(
            "+1",
            xsd::INTEGER,
        )));
        let dict_plus_one = txn.intern_key(&plus_one_key).unwrap();
        assert_eq!(dict_plus_one.tag(), Tag::Delta);
        txn.insert([s, p, dict_one, Id::DEFAULT_GRAPH]).unwrap();
        txn.insert([s, p_lex, dict_plus_one, Id::DEFAULT_GRAPH])
            .unwrap();
        txn.commit().unwrap();

        let queries = [
            // Dictionary-stored "1"^^xsd:integer vs constant 1 vs computed inline (0 + 1), both orders,
            // plus nested RDF 1.2 triple terms and distinct lexical "+1"^^xsd:integer.
            "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
            CONSTRUCT {
                <urn:s> <urn:eq> ?v .
                <urn:s> <urn:eq> 1 .
                <urn:s> <urn:eq> ?c .
                <urn:s> <urn:eq> ?plus .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?v )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> 1 )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?c )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?plus )>> .
            } WHERE {
                <urn:s> <urn:p> ?v .
                <urn:s> <urn:p_lex> ?plus .
                VALUES ?dup { 1 2 3 }
                BIND(0 + 1 AS ?c)
            }",
            // Reverse order: inline constant & computed binding first, dictionary binding second!
            "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
            CONSTRUCT {
                <urn:s> <urn:eq> 1 .
                <urn:s> <urn:eq> ?c .
                <urn:s> <urn:eq> ?v .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> 1 )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?v )>> .
            } WHERE {
                <urn:s> <urn:p> ?v .
                VALUES ?dup { 1 2 3 }
                BIND(0 + 1 AS ?c)
            }",
        ];
        for q in queries {
            assert_matches_reference(store.snapshot(), q);
        }
        // Verify row limits count deduplicated unique triples (2 for `eq` + 2 for `t` = 4), not duplicates.
        let eager = query(
            store.snapshot(),
            queries[0],
            &QueryOptions {
                max_rows: Some(4),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(eager.triples().len(), 4);
    }

    #[test]
    fn construct_nan_payloads_and_dict_nan_dedup_identically() {
        use crate::id::Tag;
        use oxrdf::vocab::xsd;

        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let s = txn
            .intern(&NamedNode::new_unchecked("urn:s").into())
            .unwrap();
        let p_dict = txn
            .intern(&NamedNode::new_unchecked("urn:p_dict").into())
            .unwrap();
        let p_custom = txn
            .intern(&NamedNode::new_unchecked("urn:p_custom").into())
            .unwrap();
        let p_neg = txn
            .intern(&NamedNode::new_unchecked("urn:p_neg").into())
            .unwrap();
        let p_stored_t = txn
            .intern(&NamedNode::new_unchecked("urn:p_stored_t").into())
            .unwrap();

        let nan_lit = oxrdf::Literal::new_typed_literal("NaN", xsd::DOUBLE);
        let raw_nan_key = crate::id::term_key(&Term::Literal(nan_lit.clone()));
        let dict_nan = txn.intern_key(&raw_nan_key).unwrap();
        assert_eq!(dict_nan.tag(), Tag::Delta);

        let custom_nan = Id::from_f64(f64::from_bits(0x7ff8_0000_0000_0010))
            .expect("custom quiet NaN payload is inlineable");
        let neg_nan = Id::from_f64(f64::from_bits(0xfff8_0000_0000_0020))
            .expect("negative NaN payload is inlineable");
        assert_eq!(custom_nan.tag(), Tag::Double);
        assert_eq!(neg_nan.tag(), Tag::Double);
        assert_ne!(custom_nan, Id::from_f64(f64::NAN).unwrap());
        assert_ne!(custom_nan, neg_nan);

        let stored_triple = txn
            .intern(&Term::Triple(Box::new(oxrdf::Triple::new(
                NamedNode::new_unchecked("urn:s"),
                NamedNode::new_unchecked("urn:p"),
                nan_lit,
            ))))
            .unwrap();

        txn.insert([s, p_dict, dict_nan, Id::DEFAULT_GRAPH])
            .unwrap();
        txn.insert([s, p_custom, custom_nan, Id::DEFAULT_GRAPH])
            .unwrap();
        txn.insert([s, p_neg, neg_nan, Id::DEFAULT_GRAPH]).unwrap();
        txn.insert([s, p_stored_t, stored_triple, Id::DEFAULT_GRAPH])
            .unwrap();
        txn.commit().unwrap();

        let queries = [
            // Dictionary-stored "NaN"^^xsd:double first, then non-canonical inline NaN payloads
            // and template constant, both top-level and inside nested RDF 1.2 triple templates.
            "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
            CONSTRUCT {
                <urn:s> <urn:eq> ?dict .
                <urn:s> <urn:eq> ?custom .
                <urn:s> <urn:eq> ?neg .
                <urn:s> <urn:eq> \"NaN\"^^xsd:double .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?dict )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?custom )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?neg )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> \"NaN\"^^xsd:double )>> .
                <urn:box> <urn:t> ?stored_t .
                <urn:box> <urn:t> ?local_t .
            } WHERE {
                <urn:s> <urn:p_dict> ?dict .
                <urn:s> <urn:p_custom> ?custom .
                <urn:s> <urn:p_neg> ?neg .
                <urn:s> <urn:p_stored_t> ?stored_t .
                VALUES ?dup { 1 2 3 }
                BIND(TRIPLE(<urn:s>, <urn:p>, ?custom) AS ?local_t)
            }",
            // Reverse order: non-canonical inline NaN payload first, then constant & dictionary NaN.
            "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
            CONSTRUCT {
                <urn:s> <urn:eq> ?custom .
                <urn:s> <urn:eq> ?neg .
                <urn:s> <urn:eq> \"NaN\"^^xsd:double .
                <urn:s> <urn:eq> ?dict .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?custom )>> .
                <urn:box> <urn:t> ?local_t .
                <urn:box> <urn:t> ?stored_t .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> \"NaN\"^^xsd:double )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?dict )>> .
            } WHERE {
                <urn:s> <urn:p_dict> ?dict .
                <urn:s> <urn:p_custom> ?custom .
                <urn:s> <urn:p_neg> ?neg .
                <urn:s> <urn:p_stored_t> ?stored_t .
                VALUES ?dup { 1 2 3 }
                BIND(TRIPLE(<urn:s>, <urn:p>, ?custom) AS ?local_t)
            }",
        ];
        for q in queries {
            assert_matches_reference(store.snapshot(), q);
        }
        // Verify row limits count only the 2 deduplicated unique triples (1 top-level + 1 nested),
        // not the 20 candidate instantiations across 2 WHERE solutions.
        let capped_q = "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
            CONSTRUCT {
                <urn:s> <urn:eq> ?dict .
                <urn:s> <urn:eq> ?custom .
                <urn:s> <urn:eq> ?neg .
                <urn:s> <urn:eq> \"NaN\"^^xsd:double .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?dict )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?custom )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> ?neg )>> .
                <urn:box> <urn:t> <<( <urn:s> <urn:p> \"NaN\"^^xsd:double )>> .
                <urn:box> <urn:t> ?stored_t .
                <urn:box> <urn:t> ?local_t .
            } WHERE {
                <urn:s> <urn:p_dict> ?dict .
                <urn:s> <urn:p_custom> ?custom .
                <urn:s> <urn:p_neg> ?neg .
                <urn:s> <urn:p_stored_t> ?stored_t .
                VALUES ?dup { 1 2 }
                BIND(TRIPLE(<urn:s>, <urn:p>, ?custom) AS ?local_t)
            }";
        let eager = query(
            store.snapshot(),
            capped_q,
            &QueryOptions {
                max_rows: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(eager.triples().len(), 2);
    }

    #[test]
    fn construct_template_blank_node_refuses_before_bnode_for_allocation() {
        use crate::algo::memory::probe;

        let store = Store::in_memory(StoreOptions::default());
        let queries = [
            (
                "CONSTRUCT { _:b <urn:p> <urn:o> } WHERE { VALUES ?x { 1 2 } }",
                128u64 + 200,
            ),
            (
                "CONSTRUCT { GRAPH _:b { <urn:s> <urn:p> <urn:o> } } WHERE { VALUES ?x { 1 2 } }",
                128u64 + 3 * (5 + 64) + 200,
            ),
        ];
        for (q, room) in queries {
            // Probe-injected failure before `bnode_for` in eager and cursor modes must fail cleanly
            // and leave 0 live bytes.
            for streaming in [false, true] {
                let hits = Arc::new(AtomicUsize::new(0));
                let observed = hits.clone();
                let hook = probe::install(
                    move |point| {
                        if let probe::Point::Allocation("construct-bnode", 1) = point {
                            observed.fetch_add(1, Ordering::Relaxed);
                        }
                    },
                    Some("construct-bnode"),
                );
                if streaming {
                    let mut cursor = graph_cursor(
                        store.snapshot(),
                        q,
                        &QueryOptions::default(),
                        &CursorOptions {
                            batch_rows: 1,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    let ctx = cursor.output_ctx();
                    let res = cursor.next_batch();
                    drop(hook);
                    assert!(matches!(res, Err(Error::Invalid(_))));
                    assert_eq!(hits.load(Ordering::Relaxed), 1);
                    drop(cursor);
                    assert_eq!(ctx.live_bytes(), 0);
                } else {
                    let res = query(store.snapshot(), q, &QueryOptions::default());
                    drop(hook);
                    assert!(matches!(res, Err(Error::Invalid(_))));
                    assert_eq!(hits.load(Ordering::Relaxed), 1);
                }
            }

            // Tight memory cap right below the 256-byte blank-node peak must refuse BEFORE
            // reaching `construct-bnode` on the second row (keeping the 2-row WHERE batch live
            // so dropping it does not free headroom between rows).
            let limit = 1 << 20;
            let mut cursor = graph_cursor(
                store.snapshot(),
                q,
                &QueryOptions {
                    max_memory_bytes: Some(limit),
                    ..Default::default()
                },
                &CursorOptions {
                    batch_rows: 2,
                    ..Default::default()
                },
            )
            .unwrap();
            let ctx = cursor.output_ctx();
            let first = cursor.next_at_most(1).unwrap().expect("first row succeeds");
            assert_eq!(first.len(), 1);
            drop(first);
            let hold = ctx.charge(limit - ctx.live_bytes() - room).unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let observed = hits.clone();
            let hook = probe::install(
                move |point| {
                    if let probe::Point::Allocation("construct-bnode", 1) = point {
                        observed.fetch_add(1, Ordering::Relaxed);
                    }
                },
                None,
            );
            let res = cursor.next_at_most(1);
            drop(hook);
            assert!(
                matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                "expected Memory refusal before blank node allocation for {q}, got {:?}",
                res.map(|b| b.map(|x| x.len()))
            );
            assert_eq!(
                hits.load(Ordering::Relaxed),
                0,
                "must refuse BEFORE bnode_for allocation for {q}"
            );
            drop(hold);
            drop(cursor);
            assert_eq!(ctx.live_bytes(), 0);
        }
    }

    #[test]
    fn construct_discarded_rows_do_not_grow_retained_alias_state() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::new();
        for i in 0..200 {
            writeln!(ttl, "<urn:r{i}> <urn:n> {i} .").unwrap();
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        let long_const = "c".repeat(200);
        let q = format!(
            "CONSTRUCT {{
                <urn:fixed> <urn:p> \"{long_const}\" .
                <urn:box> <urn:rej1> <<( ?local_iri <urn:p> ?missing )>> .
                ?bad_subj <urn:rej2> <<( ?local_iri <urn:p> ?local_lit )>> .
                GRAPH ?local_iri {{ ?bad_subj <urn:rej3> ?local_lit }}
                ?last_s <urn:done> <urn:ok> .
            }} WHERE {{
                ?r <urn:n> ?n .
                BIND(IRI(CONCAT(\"urn:dyn:\", STR(?n))) AS ?local_iri)
                BIND(CONCAT(\"{}\", STR(?n)) AS ?local_lit)
                BIND(\"not_a_subject\" AS ?bad_subj)
                BIND(IF(?n = 199, ?r, ?missing) AS ?last_s)
            }} ORDER BY ?n",
            "m".repeat(200)
        );
        let pool = crate::sparql::pool::QueryPool::new(16 << 20);
        let mut cursor = graph_cursor(
            store.snapshot(),
            &q,
            &QueryOptions {
                pool: Some(pool.clone()),
                ..Default::default()
            },
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let batch = cursor
            .next_batch()
            .unwrap()
            .expect("single constant triple emitted on first row");
        assert_eq!(batch.len(), 1);
        assert_eq!(cursor.status(), CursorStatus::Open);
        let charge_after_first = cursor.seen_charge.bytes();
        assert_eq!(cursor.dedup.retained_alias_entries(), 0);
        let last_batch = cursor
            .next_batch()
            .unwrap()
            .expect("final distinct triple emitted on deterministically last row");
        assert_eq!(last_batch.len(), 1);
        assert_eq!(
            cursor.status(),
            CursorStatus::Open,
            "cursor must still be open when inspecting retained alias state"
        );
        assert_eq!(cursor.seen.len(), 2);
        assert_eq!(
            cursor.dedup.retained_alias_entries(),
            0,
            "discarded rows must not add retained CONSTRUCT alias entries"
        );
        assert!(
            cursor.seen_charge.bytes() <= charge_after_first,
            "discarded rows must not grow retained seen_charge"
        );
        drop(batch);
        drop(last_batch);
        assert!(cursor.next_batch().unwrap().is_none());
        assert_eq!(cursor.status(), CursorStatus::Complete);
        drop(cursor);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn construct_deep_nested_template_inline_double_under_tight_cap() {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:seed> <urn:p> <urn:o> .\n".to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        // Build a 16-level nested triple pattern whose leaf is an inline subnormal xsd:double
        // (`f64::from_bits(0x10)` has zero low 4 bits, so it encodes inline as `Tag::Double`).
        let subnormal_lex = oxsdatatypes::Double::from(f64::from_bits(0x10)).to_string();
        let inline_id =
            crate::id::inline_literal(&subnormal_lex, oxrdf::vocab::xsd::DOUBLE.as_str())
                .expect("f64::from_bits(0x10) must encode inline");
        assert_eq!(inline_id.tag(), crate::id::Tag::Double);
        let mut expr = format!("\"{subnormal_lex}\"^^<http://www.w3.org/2001/XMLSchema#double>");
        for depth in 0..16 {
            expr = format!("<<( <urn:n{depth}> <urn:p> {expr} )>>");
        }
        let q = format!(
            "CONSTRUCT {{ <urn:root> <urn:nested> {expr} }} WHERE {{ VALUES ?i {{ 1 2 3 }} }}"
        );
        // Tight cap: far below 16 * 1024 * 2 (~32 KiB) of accumulated dead leaf charges, yet
        // comfortably covers one scoped leaf decode + single encoded key buffer + final triple.
        let tight = QueryOptions {
            max_memory_bytes: Some(20 << 10),
            ..Default::default()
        };
        let eager = query(store.snapshot(), &q, &tight).unwrap();
        assert_eq!(eager.triples().len(), 1);
        let eager_ctx = eager.test_context().clone();
        drop(eager);
        assert_eq!(eager_ctx.live_bytes(), 0);

        let limit = 1 << 20;
        let mut cursor = graph_cursor(
            store.snapshot(),
            &q,
            &QueryOptions {
                max_memory_bytes: Some(limit),
                ..Default::default()
            },
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let cursor_ctx = cursor.output_ctx();
        // Leave only 20 KiB above open cursor baseline (well below 16 * 1024 * 2 dead-leaf peak).
        let hold = cursor_ctx
            .charge(limit - cursor_ctx.live_bytes() - (20 << 10))
            .unwrap();
        let mut count = 0;
        while let Some(batch) = cursor.next_batch().unwrap() {
            count += batch.len();
        }
        assert_eq!(count, 1);
        drop(hold);
        drop(cursor);
        assert_eq!(cursor_ctx.live_bytes(), 0);
    }

    #[test]
    fn construct_cancels_mid_large_local_key_normalization() {
        use crate::algo::memory::probe;

        let store = Store::in_memory(StoreOptions::default());
        let big = "k".repeat(64 << 10);
        // Template has a 64 KiB constant; WHERE synthesizes a matching 64 KiB Tag::Local literal.
        let q = format!(
            "CONSTRUCT {{ <urn:s> <urn:p> \"{big}\" . <urn:s> <urn:p> ?o }}
             WHERE {{ BIND(CONCAT(\"{}\", \"{}\") AS ?o) }}",
            &big[..32 << 10],
            &big[32 << 10..]
        );

        for streaming in [false, true] {
            let cancel = Arc::new(AtomicBool::new(false));
            let in_norm = Arc::new(AtomicBool::new(false));
            let norm_chunks = Arc::new(AtomicUsize::new(0));
            let c_flag = cancel.clone();
            let c_norm = in_norm.clone();
            let c_count = norm_chunks.clone();
            // Arm cancellation only after Triple 1 emits ("construct-literal"), then cancel
            // on chunk #2 of normalizing the single 64 KiB Tag::Local key `?o` (out of 16+ chunks).
            let hook = probe::install(
                move |point| match point {
                    probe::Point::Allocation("construct-literal", 1) => {
                        c_norm.store(true, Ordering::Relaxed);
                    }
                    probe::Point::Allocation("construct-key-chunk", 1)
                        if c_norm.load(Ordering::Relaxed)
                            && c_count.fetch_add(1, Ordering::Relaxed) + 1 == 2 =>
                    {
                        c_flag.store(true, Ordering::Relaxed);
                    }
                    _ => {}
                },
                None,
            );
            if streaming {
                let pool = crate::sparql::pool::QueryPool::new(16 << 20);
                let mut cursor = graph_cursor(
                    store.snapshot(),
                    &q,
                    &QueryOptions {
                        cancel: Some(cancel.clone()),
                        pool: Some(pool.clone()),
                        ..Default::default()
                    },
                    &CursorOptions {
                        batch_rows: 1,
                        ..Default::default()
                    },
                )
                .unwrap();
                let mut saw_cancel = false;
                loop {
                    match cursor.next_batch() {
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(Error::Cancelled) => {
                            saw_cancel = true;
                            break;
                        }
                        Err(other) => panic!("expected Cancelled, got {other}"),
                    }
                }
                drop(hook);
                assert!(saw_cancel, "streaming CONSTRUCT must cancel mid-local-key");
                assert_eq!(
                    norm_chunks.load(Ordering::Relaxed),
                    2,
                    "cancellation must stop immediately on chunk 2 of the 64 KiB local key"
                );
                assert_eq!(cursor.status(), CursorStatus::Failed);
                drop(cursor);
                assert_eq!(pool.granted(), 0);
            } else {
                let pool = crate::sparql::pool::QueryPool::new(16 << 20);
                let res = query(
                    store.snapshot(),
                    &q,
                    &QueryOptions {
                        cancel: Some(cancel.clone()),
                        pool: Some(pool.clone()),
                        ..Default::default()
                    },
                );
                drop(hook);
                assert!(
                    matches!(res, Err(Error::Cancelled)),
                    "eager CONSTRUCT must cancel mid-local-key"
                );
                assert_eq!(
                    norm_chunks.load(Ordering::Relaxed),
                    2,
                    "cancellation must stop immediately on chunk 2 of the 64 KiB local key"
                );
                assert_eq!(pool.granted(), 0);
            }
        }
    }

    #[test]
    fn construct_const_terms_equal_cancels_mid_long_datatype_and_lang() {
        use crate::algo::memory::probe;

        let store = Store::in_memory(StoreOptions::default());
        let big_dt = format!("urn:dt:{}", "d".repeat(32 << 10));
        let big_lang = format!("en-x{}", "-aaaa".repeat(7000));
        // Duplicate template literals with identical >32 KiB datatype IRI / language tag force
        // `const_terms_equal_checked` during template compilation; cancelling mid-comparison must
        // stop after polling only a few 4 KiB chunks.
        let queries = [
            format!(
                "CONSTRUCT {{ <urn:s> <urn:p1> \"v\"^^<{big_dt}> . <urn:s> <urn:p2> \"v\"^^<{big_dt}> }} WHERE {{ VALUES ?x {{ 1 }} }}"
            ),
            format!(
                "CONSTRUCT {{ <urn:s> <urn:p1> \"v\"@{big_lang} . <urn:s> <urn:p2> \"v\"@{big_lang} }} WHERE {{ VALUES ?x {{ 1 }} }}"
            ),
        ];
        for q in queries {
            // Measure total chunk checkpoints for the uncancelled query; the final ~10 chunks
            // belong to `const_terms_equal_checked` comparing the >32 KiB datatype/language tag
            // (followed by 1 chunk for `"v"`). Cancelling 4 chunks before the end interrupts
            // directly inside `const_terms_equal_checked`.
            let total = Arc::new(AtomicUsize::new(0));
            let t_count = total.clone();
            let measure_hook = probe::install(
                move |point| {
                    if let probe::Point::Allocation("construct-key-chunk", 1) = point {
                        t_count.fetch_add(1, Ordering::Relaxed);
                    }
                },
                None,
            );
            let ok = query(store.snapshot(), &q, &QueryOptions::default()).unwrap();
            drop(measure_hook);
            assert_eq!(ok.triples().len(), 2);
            let total_chunks = total.load(Ordering::Relaxed);
            assert!(
                total_chunks >= 30,
                "expected chunked hashing + const_terms_equal_checked polls, got {total_chunks}"
            );

            let cancel_at = total_chunks - 4;
            let pool = crate::sparql::pool::QueryPool::new(16 << 20);
            let cancel = Arc::new(AtomicBool::new(false));
            let chunks = Arc::new(AtomicUsize::new(0));
            let c_flag = cancel.clone();
            let c_count = chunks.clone();
            let hook = probe::install(
                move |point| {
                    if let probe::Point::Allocation("construct-key-chunk", 1) = point
                        && c_count.fetch_add(1, Ordering::Relaxed) + 1 == cancel_at
                    {
                        c_flag.store(true, Ordering::Relaxed);
                    }
                },
                None,
            );
            let res = query(
                store.snapshot(),
                &q,
                &QueryOptions {
                    cancel: Some(cancel.clone()),
                    pool: Some(pool.clone()),
                    ..Default::default()
                },
            );
            drop(hook);
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "expected cancellation mid-const-equality"
            );
            assert_eq!(chunks.load(Ordering::Relaxed), cancel_at);
            assert_eq!(pool.granted(), 0);
        }
    }
}
