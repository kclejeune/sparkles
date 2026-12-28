//! Operators that map each input row to any number of output rows on their own: index
//! joins, LET, UNFOLD and triple-term decomposition in input order, transitive paths
//! from the start nodes of their input, LATERAL, ARQ property functions, registered
//! property functions that declare a prefix output over an input, and text, hybrid,
//! history and spatial calls whose arguments their input binds. Each input
//! batch runs through the eager kernel. Compiled paths resume within each input row.
//! Output is charged state that later pulls
//! resume, so one batch that expands into many solutions leaves the following batches
//! bounded by the caller's cap. The input demand follows the expansion seen so far.
use super::{Buffer, CursorOptions, Operator, PendingBuffer, copy_rows, exec};
use crate::error::Result;
use crate::id::Id;
use crate::sparql::charged::IdSet;
use crate::sparql::ctx::{Ctx, OwnedCharge};
use crate::sparql::plan::{Kind, Node};
use crate::sparql::table::{Table, VarId};
use std::sync::Arc;

/// Whether a plan node runs as an expanding operator over its input's batches.
pub(super) fn eligible(node: &Node) -> bool {
    match &node.kind {
        Kind::IndexJoin(_)
        | Kind::UnionIndexJoin(_)
        | Kind::Assign(..)
        | Kind::Unfold { .. }
        | Kind::Unpack { .. } => node.children.len() == 1,
        // LATERAL evaluates its right side for each left row (remote LATERAL sends
        // distinct inputs in bulk requests, holding unfilled rows until more input
        // arrives and caching answers), and an ARQ property function solves each input
        // row, so the output of an input batch is the output of those rows.
        Kind::Lateral(_) => node.children.len() == 1,
        Kind::PropertyFn(_) => node.children.len() == 1,
        // A registered property function only when its registration declares that a
        // prefix of its input gives a prefix of its output.
        Kind::RegisteredProperty(spec) => spec.prefix_output() && node.children.len() == 1,
        // A path from the start nodes of its input (the last child), after the edge
        // plan when it has one.
        Kind::Path {
            bound_from_left: true,
            spec,
        } => node.children.len() == 1 + usize::from(spec.edge_vars.is_some()),
        // A text or hybrid search over its group searches once per distinct query
        // value and joins the hits to the rows with that value, and `maxHits` bounds
        // each search. A hybrid search whose vector candidates come from its input
        // ranks them all at once, so it reads its whole input.
        Kind::TextSearch(spec) => spec.needs_input() && node.children.len() == 1,
        Kind::HybridSearch(spec) => {
            spec.needs_input()
                && !spec.vector.as_ref().is_some_and(|v| v.candidates)
                && node.children.len() == 1
        }
        // A vector search whose query vector the group binds searches once per
        // distinct query value, and `k` bounds each search. With `candidates:join`
        // it ranks the subjects of all of its rows at once, so it reads its whole
        // input.
        Kind::VectorSearch(spec) => {
            spec.needs_input()
                && !spec.candidates
                && !spec.order_fallback
                && node.children.len() == 1
        }
        // History changes over the group look up the changes of each row's bound
        // values, and `hist:limit` bounds each lookup.
        Kind::HistoryChanges(_) => node.children.len() == 1,
        // A spatial call whose arguments the group binds searches once per distinct
        // binding of its arguments, and the limit bounds each search.
        Kind::SpatialPf(spec) => spec.needs_input() && node.children.len() == 1,
        _ => false,
    }
}

/// The variables an expanding operator may bind in a row whose input leaves them
/// unbound, which moves the row out of its input's order on them.
pub(super) fn fills(node: &Node) -> Vec<VarId> {
    match &node.kind {
        Kind::IndexJoin(spec) | Kind::UnionIndexJoin(spec) => spec
            .probes
            .iter()
            .flat_map(|probe| probe.scan.cols.iter().map(|&(_, v)| v))
            .collect(),
        Kind::Assign(v, _) => vec![*v],
        Kind::Unfold { var, second, .. } => std::iter::once(*var).chain(*second).collect(),
        Kind::Unpack { parts, .. } => parts
            .iter()
            .filter_map(|p| match p {
                crate::sparql::plan::PathEnd::Var(v) => Some(*v),
                crate::sparql::plan::PathEnd::Const(_) => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) struct Expand {
    node: Node,
    pending: PendingBuffer,
    seeded: Option<super::seeded::Seeds>,
    compound: Option<Box<super::walk::Compound>>,
    template: Option<Box<crate::sparql::lateral_batch::Template>>,
    /// Output rows per input row in the batches so far, at least one.
    ratio: f64,
    /// A path's edge relation and its charge, once its edge plan has been read.
    edges: Option<(crate::sparql::exec::PathEdges, OwnedCharge)>,
    /// The kernel's counters, added up over the batches it ran.
    counters: Option<serde_json::Map<String, serde_json::Value>>,
    /// The distinct calls a search over its group has made, held against the cap that
    /// one eager call holds over its whole input.
    calls: Option<Calls>,
    /// A remote LATERAL's loop, once it has read input.
    remote: Option<Box<Remote>>,
    /// The note of the operator's plan node, from the batches so far.
    note: Option<String>,
}

/// A remote LATERAL across its input's batches.
struct Remote {
    run: crate::sparql::enhancer::RemoteRun,
    /// Input rows, of which those from `at` on have still to be joined.
    held: Option<Buffer>,
    at: usize,
    /// The charge of the answers the loop keeps for inputs that later rows repeat;
    /// distinct keys and inputs are charged continuously on `run`.
    answers: OwnedCharge,
}

impl Remote {
    /// The end of the held rows that can be joined, which start at `at`.
    fn answered(&self, spec: &crate::sparql::lateral::LateralSpec) -> usize {
        match &self.held {
            Some(held) => self.run.answered(spec, &held.table, self.at),
            None => self.at,
        }
    }
}

/// The distinct argument values of a search over its group across all of its batches.
struct Calls {
    keys: CallKeys,
    charge: OwnedCharge,
}

/// The distinct argument values a search has made calls with, and the cap on them.
struct CallKeys {
    seen: IdSet<Vec<Id>>,
    /// The most distinct values the eager kernel searches.
    limit: usize,
    /// The identifiers of the widest key held, which every key of one search shares.
    /// It outlives the batch that added the keys, so a later batch whose rows make no
    /// call keeps their charge.
    width: usize,
}

impl CallKeys {
    fn new(limit: usize) -> Self {
        Self {
            seen: IdSet::default(),
            limit,
            width: 0,
        }
    }

    /// Add the keys of one batch, refusing it once the distinct keys pass the cap as the
    /// eager kernel refuses its whole input, and return the bytes the set then holds.
    fn add(&mut self, keys: impl Iterator<Item = Option<Vec<Id>>>) -> Result<u64> {
        for key in keys.flatten() {
            self.width = self.width.max(key.len());
            if self.seen.insert(key) && self.seen.len() > self.limit {
                return Err(crate::Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Rows,
                    limit: self.limit as u64,
                    requested: self.seen.len() as u64,
                }));
            }
        }
        Ok(self.seen.capacity() as u64 * call_bytes(self.width.max(1)))
    }
}

/// Merge one batch's kernel counters into `total` as one eager call over all of the
/// batches reports them. Counts of work add up and other values keep the latest. A
/// vector search reports the properties of the index from its first search, present or
/// absent, so once `total` holds a search (its `method`) a later batch adds none of
/// them, and its `method` becomes `mixed` when batches differ.
fn merge_counters(
    total: &mut serde_json::Map<String, serde_json::Value>,
    batch: serde_json::Map<String, serde_json::Value>,
    vector: bool,
) {
    let searched = vector && total.contains_key("method");
    for (key, value) in batch {
        if searched && exec::vector_counter_is_property(&key) {
            continue;
        }
        let merged = match total.get(&key) {
            None => value,
            Some(before) if vector && key == "method" => match *before == value {
                true => continue,
                false => "mixed".into(),
            },
            Some(before) => match (before.as_u64(), value.as_u64()) {
                (Some(a), Some(b)) => a.saturating_add(b).into(),
                _ => value,
            },
        };
        total.insert(key, merged);
    }
}

/// The arguments of one input row's call, `None` where the row makes no call.
type RowKey<'a> = Box<dyn Fn(usize) -> Option<Vec<Id>> + 'a>;

/// The bytes a set of distinct calls holds per value of `width` identifiers, with the
/// hash table's slot and the vector's header.
fn call_bytes(width: usize) -> u64 {
    (width * std::mem::size_of::<Id>() + 2 * std::mem::size_of::<Vec<Id>>()) as u64
}

impl Expand {
    pub(super) fn new(node: Node) -> Self {
        Self {
            node,
            pending: PendingBuffer::default(),
            seeded: None,
            compound: None,
            template: None,
            ratio: 1.0,
            edges: None,
            counters: None,
            calls: None,
            remote: None,
            note: None,
        }
    }

    /// The description of the operator's plan node with its note over the batches so
    /// far, as one eager run describes it, when the kernel notes its runs.
    pub(super) fn description(&self) -> Option<String> {
        self.note
            .as_ref()
            .map(|note| format!("{} {note}", self.node.desc))
    }

    /// Count the distinct calls of a search's input batch, and refuse the batch, as the
    /// eager kernel refuses its whole input, once they pass the kernel's cap. A batch
    /// runs one search per distinct value, so without the count a stream of batches
    /// would search more distinct values than one eager call admits.
    fn count_calls(&mut self, ctx: &Arc<Ctx>, input: &Table) -> Result<()> {
        let (limit, keys): (usize, RowKey<'_>) = match &self.node.kind {
            Kind::TextSearch(spec) => {
                let Some(col) = spec.query_var.and_then(|v| input.col_of(v)) else {
                    return Ok(());
                };
                (
                    exec::MAX_TEXT_QUERIES,
                    Box::new(move |r| {
                        let id = input.get(r, col);
                        (id != Id::UNDEF).then(|| vec![id])
                    }),
                )
            }
            Kind::VectorSearch(spec) => {
                let crate::sparql::plan::VectorQuery::Var(var) = spec.query else {
                    return Ok(());
                };
                let Some(col) = input.col_of(var) else {
                    return Ok(());
                };
                (
                    exec::MAX_QUERY_VECTORS,
                    Box::new(move |r| {
                        let id = input.get(r, col);
                        (id != Id::UNDEF).then(|| vec![id])
                    }),
                )
            }
            Kind::HybridSearch(spec) => {
                let key = crate::sparql::hybrid::query_key(spec, input);
                (
                    crate::sparql::hybrid::MAX_QUERIES,
                    Box::new(move |r| key(r).map(|(t, v)| vec![t, v])),
                )
            }
            #[cfg(feature = "geo")]
            Kind::SpatialPf(spec) => {
                let Some(slots) = spec.deferred.as_deref() else {
                    return Ok(());
                };
                (
                    crate::geo::exec::MAX_ARGUMENT_BINDINGS,
                    Box::new(crate::geo::exec::argument_key(slots, input)),
                )
            }
            _ => return Ok(()),
        };
        let calls = match &mut self.calls {
            Some(calls) => calls,
            None => self.calls.insert(Calls {
                keys: CallKeys::new(limit),
                charge: OwnedCharge::new(ctx, 0)?,
            }),
        };
        let bytes = calls.keys.add((0..input.len).map(keys))?;
        calls.charge.resize(bytes)
    }

    /// The kernel's counters over the batches so far, as one eager run reports them.
    pub(super) fn counters(&self) -> Option<&serde_json::Map<String, serde_json::Value>> {
        self.counters.as_ref()
    }

    /// Add one batch's counters as one eager call over all of the batches reports them.
    fn add_counters(&mut self, batch: Option<serde_json::Map<String, serde_json::Value>>) {
        let Some(batch) = batch else { return };
        let vector = matches!(self.node.kind, Kind::VectorSearch(_));
        merge_counters(
            self.counters.get_or_insert_with(Default::default),
            batch,
            vector,
        );
    }

    pub(super) fn done(&self, child_done: bool) -> bool {
        child_done
            && self.pending.is_empty()
            && self.seeded.is_none()
            && self.compound.is_none()
            && self.remote.as_ref().is_none_or(|r| r.held.is_none())
    }

    /// Join the next held rows of a remote LATERAL whose inputs have answers. When the
    /// next row's input has none, first send one wave of requests, after reading another
    /// input batch if the unanswered inputs do not fill a request. The rows of a wave
    /// therefore come out before the next wave is sent, and a consumer that stops early
    /// sends no further request. A request carries `bulk` inputs, so the loop holds the
    /// rows of a partial request until the input brings more inputs or ends.
    fn remote(
        &mut self,
        ctx: &Arc<Ctx>,
        child: &mut Operator,
        options: &CursorOptions,
    ) -> Result<Option<Buffer>> {
        let Kind::Lateral(spec) = &self.node.kind else {
            unreachable!("a remote loop is a LATERAL")
        };
        let rl = spec.service.as_deref().expect("a remote loop");
        let remote = match &mut self.remote {
            Some(remote) => remote,
            None => self.remote.insert(Box::new(Remote {
                run: crate::sparql::enhancer::RemoteRun::new(ctx, spec, rl)?,
                held: None,
                at: 0,
                answers: OwnedCharge::new(ctx, 0)?,
            })),
        };
        let mut end = remote.answered(spec);
        if end == remote.at {
            if !child.done
                && !remote.run.fills_request(rl)
                && let Some(batch) = child.next(ctx, options, options.batch_rows.max(1))?
            {
                remote.run.add(ctx, spec, rl, &batch.table)?;
                // Keys and inputs are already charged on `remote.run`; admit any cached
                // answers read during `add` before any request is sent.
                remote.answers.resize(remote.run.answer_bytes())?;
                match remote.held.take() {
                    Some(held) => {
                        // the joined rows leave before the new ones come
                        let mut rest = match remote.at {
                            0 => held,
                            at => copy_rows(ctx, &held.table, at, held.table.len - at)?
                                .expect("rows without an answer"),
                        };
                        super::merge::append(ctx, &mut rest, &batch.table, 0..batch.table.len)?;
                        remote.held = Some(rest);
                    }
                    None => remote.held = Some(batch),
                }
                remote.at = 0;
                end = remote.answered(spec);
            }
            if end == remote.at {
                let Remote { run, answers, .. } = &mut **remote;
                run.send(ctx, spec, rl, child.done, 1, &mut |bytes| {
                    answers.resize(bytes)
                })?;
                end = remote.answered(spec);
            }
        }
        self.counters = Some(remote.run.stats.counters());
        self.note = Some(remote.run.stats.note());
        if end == remote.at {
            return Ok(None);
        }
        let held = remote.held.take().expect("answered rows");
        let from = std::mem::replace(&mut remote.at, end);
        let len = held.table.len;
        let prefix = match (from, end == len) {
            (0, true) => held,
            (_, last) => {
                let prefix = copy_rows(ctx, &held.table, from, end - from)?.expect("answered rows");
                if !last {
                    remote.held = Some(held);
                }
                prefix
            }
        };
        if remote.held.is_none() {
            remote.at = 0;
        }
        let table = remote.run.join(ctx, spec, &prefix.table, &self.node.vars)?;
        drop(prefix);
        // The loop's kernel runs outside the eager executor, which counts its rows.
        ctx.produced(table.len())?;
        self.counters = Some(remote.run.stats.counters());
        let charge = OwnedCharge::new(ctx, super::capacity_bytes(&table))?;
        Ok(Some(Buffer { table, charge }))
    }

    pub(super) fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        vars: &[VarId],
        cap: usize,
        prior_rows: usize,
    ) -> Result<Option<Buffer>> {
        let (child, edge_plan) = match children {
            [edges, input] => (input, Some(edges)),
            [input] => (input, None),
            _ => unreachable!("an expanding operator has one input"),
        };
        if let (Some(edge_plan), Kind::Path { spec, .. }) = (edge_plan, &self.node.kind)
            && self.edges.is_none()
        {
            self.edges = Some(super::walk::read_edges(ctx, spec, edge_plan, options)?);
        }
        loop {
            ctx.check()?;
            if !self.pending.is_empty() {
                return self.pending.take_batch(ctx, cap);
            }
            if let (Some(walk), Kind::Path { spec, .. }) = (&mut self.compound, &self.node.kind) {
                if let Some(batch) = walk.next(ctx, spec, vars, cap)? {
                    ctx.produced(batch.table.len)?;
                    return Ok(Some(batch));
                }
                self.compound = None;
            }
            if let (Some(seeds), Kind::Path { spec, .. }) = (&mut self.seeded, &self.node.kind) {
                if let Some(batch) = seeds.next(ctx, spec, vars, cap)? {
                    ctx.produced(batch.table.len)?;
                    return Ok(Some(batch));
                }
                self.seeded = None;
            }
            if child.done && self.remote.as_ref().is_none_or(|r| r.held.is_none()) {
                return Ok(None);
            }
            if matches!(&self.node.kind, Kind::Lateral(spec) if spec.service.is_some()) {
                // A remote LATERAL's requests carry many inputs each, so it reads whole
                // batches and keeps what the caller did not take for the next pulls.
                if let Some(mut output) = self.remote(ctx, child, options)? {
                    output.project(vars)?;
                    if !output.table.is_empty() {
                        self.pending.set(output);
                    }
                }
                continue;
            }
            // Ask for about as many input rows as fill the cap at the expansion seen
            // so far, so that the caller's demand bounds the input too.
            let want = ((cap as f64 / self.ratio) as usize).clamp(1, cap);
            let Some(input) = child.next(ctx, options, want)? else {
                return Ok(None);
            };
            let input = if let Kind::Path { spec, .. } = &self.node.kind {
                if spec.compound.is_some() {
                    self.compound = Some(super::walk::Compound::new(ctx, spec, Some(input))?);
                    continue;
                }
                let mut slot = Some(input);
                if let Some(seeds) = super::seeded::Seeds::bound(spec, &mut slot) {
                    self.seeded = Some(seeds);
                    continue;
                }
                slot.unwrap()
            } else {
                input
            };
            let rows = input.table.len;
            self.count_calls(ctx, &input.table)?;
            let Buffer { table, charge } = input;
            let mut input = Some(crate::sparql::table::Materialized::with_owned(
                table, charge,
            )?);
            let mut output = match (&self.edges, &self.node.kind) {
                (Some((edges, _)), Kind::Path { spec, .. }) => {
                    let input = input.take().expect("one input table per batch");
                    let table = exec::path_batch(ctx, spec, edges, &input.table, &self.node.vars)?;
                    // Keep the actual input allocation paid through output admission.
                    // The path kernel's own output admission remains a separate edge.
                    let charge = OwnedCharge::new(ctx, super::capacity_bytes(&table))?;
                    Buffer { table, charge }
                }
                _ => {
                    let info = child.info.clone();
                    let (mut output, ran) = exec::execute_expansion(
                        ctx,
                        &self.node,
                        prior_rows,
                        Some(&mut self.template),
                        &mut |_| {
                            Ok((
                                input.take().expect("one input table per batch"),
                                info.clone(),
                            ))
                        },
                    )?;
                    self.add_counters(ran.counters);
                    if output.lease.is_none() {
                        return Err(crate::Error::invalid(
                            "expansion output lost its admitted input credit",
                        ));
                    }
                    let charge = OwnedCharge::adopt(ctx, &mut output.lease)?;
                    Buffer {
                        table: output.table,
                        charge,
                    }
                }
            };
            output.project(vars)?;
            if rows > 0 {
                self.ratio = (output.table.len as f64 / rows as f64).max(1.0);
            }
            if !output.table.is_empty() {
                self.pending.set(output);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A batch whose rows make no call holds the keys earlier batches added, so the
    /// bytes it reports for them do not shrink (Sol review of item 829, finding 3).
    #[test]
    fn a_batch_without_calls_keeps_the_charge_of_the_keys_held() {
        let mut keys = CallKeys::new(usize::MAX);
        let wide = keys
            .add((0..100u64).map(|i| Some(vec![Id(i), Id(i + 1), Id(i + 2), Id(i + 3)])))
            .unwrap();
        assert!(wide >= 100 * call_bytes(4), "{wide}");
        let after = keys.add((0..100).map(|_| None)).unwrap();
        assert_eq!(after, wide);
        let narrower = keys.add(std::iter::once(Some(vec![Id(7)]))).unwrap();
        assert!(narrower >= wide, "{narrower} < {wide}");
    }

    /// The cap counts distinct keys over every batch, as one eager call counts them.
    #[test]
    fn the_cap_counts_distinct_keys_across_batches() {
        let mut keys = CallKeys::new(3);
        keys.add([Some(vec![Id(1)]), Some(vec![Id(2)])].into_iter())
            .unwrap();
        keys.add([Some(vec![Id(1)]), Some(vec![Id(3)])].into_iter())
            .unwrap();
        assert!(matches!(
            keys.add(std::iter::once(Some(vec![Id(4)]))),
            Err(crate::Error::BudgetExceeded(b)) if b.limit == 3 && b.requested == 4
        ));
    }

    /// A vector search keeps the index properties of its first search, including the
    /// ones it did not report, and a batch without a search freezes nothing (Sol review
    /// of item 829, round 2, finding 3).
    #[test]
    fn vector_counters_keep_the_first_search_properties() {
        let map = |v: serde_json::Value| v.as_object().unwrap().clone();
        let mut total = serde_json::Map::new();
        merge_counters(&mut total, map(serde_json::json!({"searches": 0})), true);
        merge_counters(
            &mut total,
            map(
                serde_json::json!({"method": "hnsw", "ef": 64, "rows": 8, "scored": 5, "searches": 1}),
            ),
            true,
        );
        merge_counters(
            &mut total,
            map(
                serde_json::json!({"method": "exact", "exactBecause": "filter", "rows": 8, "scored": 8, "searches": 1}),
            ),
            true,
        );
        assert_eq!(
            serde_json::Value::Object(total),
            serde_json::json!({"method": "mixed", "ef": 64, "rows": 8, "scored": 13, "searches": 2})
        );
    }
}
