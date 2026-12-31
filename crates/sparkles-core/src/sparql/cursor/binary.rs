//! The cursor's binary join operator: build one input, then resume compatible probe rows
//! without materializing the join's output or a Cartesian vector of matching row pairs.
//!
//! The hash kernel of [`crate::sparql::join::hash`] groups the build rows by key and
//! finds the pairs of each probe batch, up to the output's room, and the operator
//! gathers the output columns from the pairs. An OPTIONAL condition is evaluated once
//! over the gathered candidate rows of a chunk, as eager left joins do.
//!
//! A query that may spill partitions both inputs to disk once the build input outgrows
//! its share of memory, and joins the partitions one pair at a time ([`super::joinspill`],
//! X08 §6.3).
use super::joinspill::JoinSpill;
use super::{Buffer, CursorOptions, Operator, merge};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::sparql::charged::{Charged, IdBuildHasher};
use crate::sparql::ctx::{Ctx, OwnedCharge, RetainedCharge};
use crate::sparql::expr::Expr;
use crate::sparql::indexjoin::{self, OptionalProbeSpec};
use crate::sparql::join::hash::{Join, Probe, composite_key};
use crate::sparql::join::inequality::{RangeIndex, RangeSpec};
use crate::sparql::plan::{JoinAlgo, Kind, Node};
use crate::sparql::table::{Table, VarId};
use std::sync::Arc;
use std::time::Instant;

pub(super) use crate::sparql::join::hash::{
    EqualityIndex, HashIndex, KeyMembers, Mode, NO_ROW, gather, map_bytes, spills,
};

/// The distinct build keys of a count by key set, charged by their allocation.
type KeySet = Charged<hashbrown::HashSet<u64, IdBuildHasher>, OwnedCharge>;

/// Probe keys looked up between checks for cancellation in a count by key set.
const PROBE_CHUNK: usize = 1024;

/// Rows of the buffer that hands a count's keys to the partitioned join.
const KEY_CHUNK: usize = 4096;

pub(super) fn eligible(node: &Node) -> bool {
    node.children.len() == 2
        && matches!(
            node.kind,
            Kind::Join { .. }
                | Kind::HalfJoin { .. }
                | Kind::Minus { .. }
                | Kind::LeftJoin { .. }
                | Kind::KeyedLeftJoin { .. }
                | Kind::KeyedJoin { .. }
                | Kind::RangeLeftJoin { .. }
                | Kind::RangeJoin { .. }
        )
}

/// The input that is streamed. It matches the planner's hash probe order: the larger
/// input of an inner hash join or a cross product, and child zero of every other join.
/// A cross product holds its build input whole, so a LIMIT over it reads only the
/// smaller input in full.
pub(super) fn probe_side(node: &Node) -> usize {
    usize::from(
        matches!(
            node.kind,
            Kind::Join {
                algo: JoinAlgo::Hash | JoinAlgo::Cross,
                ..
            }
        ) && node.children[0].est < node.children[1].est,
    )
}

/// Hash / spill partition key for [`Binary`] and [`JoinSpill`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JoinKey {
    /// No equality to partition on. One build stream is joined in chunks.
    Blocks,
    /// SPARQL value equality, with a residual expression on candidate pairs.
    Equality(usize, usize),
    /// Single shared column `(probe_col, build_col)`.
    Single(usize, usize),
    /// Composite hash of multiple shared columns that are bound on every probe row (used by
    /// scoped `MINUS` to hash on `(active_graph, user_keys...)` so rows neither collide
    /// across disjoint graphs nor pile into one bucket inside a single large graph).
    Composite {
        probe_cols: Vec<usize>,
        build_cols: Vec<usize>,
    },
}

impl JoinKey {
    #[inline]
    pub(super) fn is_composite(&self) -> bool {
        matches!(self, JoinKey::Composite { .. })
    }

    #[inline]
    pub(super) fn build_key(&self, table: &Table, row: usize) -> Id {
        match self {
            JoinKey::Blocks | JoinKey::Equality(..) => unreachable!("not an identity index"),
            JoinKey::Single(_, b) => table.cols[*b][row],
            JoinKey::Composite { build_cols, .. } => {
                composite_key(build_cols, |c| table.cols[c][row])
            }
        }
    }

    #[inline]
    pub(super) fn probe_cols(&self) -> Option<&[usize]> {
        match self {
            JoinKey::Blocks | JoinKey::Equality(..) | JoinKey::Single(_, _) => None,
            JoinKey::Composite { probe_cols, .. } => Some(probe_cols),
        }
    }
}

/// Per-batch optional-probe state for cursor `LeftJoin` when probing the right-hand
/// triple pattern for bound left-side keys is cheaper than materializing the full right
/// scan.
pub(super) struct OptionalProbeState {
    plan: OptionalProbeSpec,
    probe_key_col: usize,
    build_key_col: usize,
    probed_keys: usize,
    stats: indexjoin::Stats,
    matched_rows: usize,
    time_ms: f64,
    used: bool,
    redacted: bool,
}

/// EXPLAIN summary reported to `cursor.rs` when `Binary` answered a `LeftJoin` via
/// optional-probe without falling back to a full right-side build.
pub(super) struct OptionalProbeReport<'a> {
    pub base_desc: &'a str,
    pub stats: &'a indexjoin::Stats,
    pub matched_rows: usize,
    pub time_ms: f64,
    pub redacted: bool,
}

pub(crate) struct Binary {
    pub(super) mode: Mode,
    pub(super) probe_side: usize,
    pub(super) columns: Vec<(Option<usize>, Option<usize>)>,
    pub(super) shared: Vec<(usize, usize)>,
    /// Probe columns in order of preference for the hash key: certain on the probe
    /// side first. The build data decides which one is used.
    pub(super) preferred: Vec<(usize, usize)>,
    /// Whether each shared column `(p, b)` is statically guaranteed non-UNDEF on the probe
    /// and build sides respectively.
    probe_certain: Vec<bool>,
    build_certain: Vec<bool>,
    pub(super) index: Option<HashIndex>,
    /// The build keys of a join that only filters its probe rows, in place of `index`.
    pub(super) members: Option<KeyMembers>,
    /// Whether the join builds `members`.
    pub(super) filters_by_key: bool,
    counting: bool,
    counts: Option<crate::sparql::join::hash::Counts<Option<RetainedCharge>>>,
    /// Before a cross builds, an equality hint from its parent FILTER.
    /// After the build, the key definition of `index`, if any. A spill
    /// clears a hint before selecting its ordinary partition key.
    index_key: Option<JoinKey>,
    /// A keyed OPTIONAL's equality ([`Kind::KeyedLeftJoin`]): its variable's column on
    /// the probe side and on the build side, and once the build input is read, its index.
    pub(super) equality: Option<(usize, usize)>,
    pub(super) equality_index: Option<EqualityIndex>,
    /// A range/band join's specification ([`Kind::RangeJoin`] / [`Kind::RangeLeftJoin`])
    /// and its built sorted integer index once the build input is read.
    pub(super) range: Option<RangeSpec>,
    pub(super) range_index: Option<RangeIndex>,
    pub(super) build: Option<Buffer>,
    pub(super) probe: Option<Buffer>,
    /// The probe row being joined.
    pub(super) row: usize,
    /// How many of the row's candidates have been visited.
    pub(super) offset: usize,
    /// Whether the row has met a matching build row so far.
    pub(super) matched: bool,
    pub(super) expression: Option<Expr>,
    /// Whether a semi, anti or MINUS join lists the probe rows that a build row
    /// matches, whatever the mode keeps, because the build input is joined in several
    /// chunks and a probe row's verdict waits for the last one.
    pub(super) deferred: bool,
    /// Whether the output must keep the probe input's order if the join spills,
    /// because an operator above relies on it.
    pub(super) ordered: bool,
    /// The variables of the probe and build inputs.
    pub(super) probe_vars: Vec<VarId>,
    pub(super) build_vars: Vec<VarId>,
    /// The planner's estimate of the build input's rows.
    pub(super) build_est: f64,
    /// The partitioned join, once the build input has spilled.
    pub(super) spill: Option<Box<JoinSpill>>,
    /// Index in `shared` of an implicit active-graph column excluded from `MINUS`
    /// user-variable domain intersection checks.
    pub(super) minus_skip: Option<usize>,
    /// Whether one accepted build row is enough for a probe row of a [`Kind::KeyedJoin`].
    witness: bool,
    /// Active optional-probe state for `LeftJoin`; cleared to `None` if execution falls
    /// back to materializing the full right child (e.g. `UNDEF` key or key budget exceeded).
    pub(super) opt_probe: Option<OptionalProbeState>,
    _charge: Option<RetainedCharge>,
}

impl Binary {
    /// `ordered` tells that an operator above relies on the probe input's order, which
    /// a spilled join then restores.
    pub(crate) fn new(ctx: &Ctx, node: &Node, ordered: bool) -> Result<Self> {
        let mode = match &node.kind {
            Kind::LeftJoin { .. } | Kind::KeyedLeftJoin { .. } | Kind::RangeLeftJoin { .. } => {
                Mode::Optional
            }
            Kind::HalfJoin { anti: false } => Mode::Semi,
            Kind::HalfJoin { anti: true } => Mode::Anti,
            Kind::Minus { .. } => Mode::Minus,
            _ => Mode::Inner,
        };
        let probe_side = probe_side(node);
        let (probe, build) = (&node.children[probe_side], &node.children[1 - probe_side]);
        // State::Binary boxes the kernel separately from its column mappings.
        let charge = ctx.retained_charge(size_of::<Self>() as u64 + node.vars.len() as u64 * 96)?;
        let columns = node
            .vars
            .iter()
            .map(|v| {
                let p = probe.vars.iter().position(|x| x == v);
                let b = if p.is_some() && probe.certain.contains(v) {
                    // Gathering a certainly bound probe value never reads the build.
                    None
                } else {
                    build.vars.iter().position(|x| x == v)
                };
                (p, b)
            })
            .collect();
        let shared: Vec<_> = probe
            .vars
            .iter()
            .enumerate()
            .filter_map(|(p, v)| build.vars.iter().position(|x| x == v).map(|b| (p, b)))
            .collect();
        let probe_certain: Vec<bool> = shared
            .iter()
            .map(|&(p, _)| probe.certain.contains(&probe.vars[p]))
            .collect();
        let build_certain: Vec<bool> = shared
            .iter()
            .map(|&(_, b)| build.certain.contains(&build.vars[b]))
            .collect();
        let minus_skip = match &node.kind {
            Kind::Minus { scope: Some(gv) } => {
                shared.iter().position(|&(p, _)| probe.vars[p] == *gv)
            }
            _ => None,
        };
        let filters_by_key =
            ctx.opt.keyset_filter && KeyMembers::decides(mode, &shared, minus_skip);
        let mut preferred = shared.clone();
        preferred.sort_by_key(|&(p, b)| {
            let is_scope = minus_skip.is_some_and(|idx| shared[idx] == (p, b));
            (!is_scope, !probe.certain.contains(&probe.vars[p]))
        });
        let expression = match &node.kind {
            Kind::LeftJoin { expr } => expr.clone(),
            Kind::KeyedLeftJoin { expr, .. }
            | Kind::KeyedJoin { expr, .. }
            | Kind::RangeLeftJoin { expr, .. }
            | Kind::RangeJoin { expr, .. } => Some(expr.clone()),
            _ => None,
        };
        let equality = match &node.kind {
            Kind::KeyedLeftJoin { left, right, .. } | Kind::KeyedJoin { left, right, .. } => probe
                .vars
                .iter()
                .position(|v| v == left)
                .zip(build.vars.iter().position(|v| v == right)),
            _ => None,
        };
        let range = match &node.kind {
            Kind::RangeLeftJoin { spec, .. } | Kind::RangeJoin { spec, .. } => Some(spec.clone()),
            _ => None,
        };
        Ok(Self {
            mode,
            probe_side,
            columns,
            shared,
            preferred,
            probe_certain,
            build_certain,
            index: None,
            members: None,
            filters_by_key,
            counting: false,
            counts: None,
            index_key: None,
            equality,
            equality_index: None,
            range,
            range_index: None,
            build: None,
            probe: None,
            row: 0,
            offset: 0,
            matched: false,
            expression,
            deferred: false,
            ordered,
            probe_vars: probe.vars.clone(),
            build_vars: build.vars.clone(),
            build_est: build.est,
            spill: None,
            minus_skip,
            witness: matches!(node.kind, Kind::KeyedJoin { witness: true, .. }),
            opt_probe: None,
            _charge: charge,
        })
    }

    pub(super) fn with_optional_probe(
        mut self,
        ctx: &Ctx,
        plan: Option<OptionalProbeSpec>,
    ) -> Self {
        self.opt_probe = plan.and_then(|plan| {
            let probe_key_col = self.probe_vars.iter().position(|v| *v == plan.key)?;
            let build_key_col = self.build_vars.iter().position(|v| *v == plan.key)?;
            Some(OptionalProbeState {
                plan,
                probe_key_col,
                build_key_col,
                probed_keys: 0,
                stats: indexjoin::Stats::default(),
                matched_rows: 0,
                time_ms: 0.0,
                used: false,
                redacted: ctx.should_redact_plan(),
            })
        });
        self
    }

    pub(super) fn opt_probe_report(&self) -> Option<OptionalProbeReport<'_>> {
        let st = self.opt_probe.as_ref()?;
        st.used.then_some(OptionalProbeReport {
            base_desc: &st.plan.right_desc,
            stats: &st.stats,
            matched_rows: st.matched_rows,
            time_ms: st.time_ms,
            redacted: st.redacted,
        })
    }

    pub(super) fn hint_lexical(&mut self, (left, right): (VarId, VarId)) {
        let (probe, build) = if self.probe_side == 0 {
            (left, right)
        } else {
            (right, left)
        };
        if self.shared.is_empty()
            && let Some(p) = self.probe_vars.iter().position(|&v| v == probe)
            && let Some(b) = self.build_vars.iter().position(|&v| v == build)
        {
            self.index_key = Some(JoinKey::Equality(p, b));
        }
    }

    pub(super) fn clear_index(&mut self) {
        self.counts = None;
        self.index = None;
        self.members = None;
        self.index_key = None;
        self.equality_index = None;
        self.range_index = None;
    }

    pub(super) fn set_probe(&mut self, probe: Option<Buffer>) {
        self.probe = probe;
    }

    /// Build `self.index` for `table` using `key`, charging any temporary composite key
    /// buffer against `ctx`.
    pub(super) fn build_index(&mut self, ctx: &Ctx, table: &Table, key: JoinKey) -> Result<()> {
        self.clear_index();
        crate::sparql::table::row_end(table.len)?;
        if self.counting
            && matches!(&key, JoinKey::Composite { build_cols, .. } if build_cols.len() == self.shared.len())
        {
            self.counts = Some(crate::sparql::join::hash::Counts::new(
                ctx,
                table,
                &self.shared,
                ctx.retained_charge(0)?,
            )?);
            return Ok(());
        }
        if self.filters_by_key
            && let JoinKey::Single(p, b) = key
        {
            self.members = Some(KeyMembers::new(ctx, &table.cols[b], p)?);
            self.index_key = Some(key);
            return Ok(());
        }
        let index = match &key {
            JoinKey::Blocks | JoinKey::Equality(..) => unreachable!("not an identity index"),
            JoinKey::Single(p, b) => {
                let certain = self
                    .shared
                    .iter()
                    .zip(&self.build_certain)
                    .any(|(&(_, col), &certain)| col == *b && certain);
                if certain {
                    HashIndex::from_bound(ctx, &table.cols[*b], *p)?
                } else {
                    HashIndex::new(ctx, table, *b, *p)?
                }
            }
            JoinKey::Composite { .. } => {
                let _charge = ctx.charge(table.len as u64 * 8 + 64)?;
                let mut keys = Vec::with_capacity(table.len);
                for row in 0..table.len {
                    if row & 4095 == 0 {
                        ctx.check()?;
                    }
                    keys.push(key.build_key(table, row));
                }
                HashIndex::from_keys(ctx, &keys, usize::MAX)?
            }
        };
        self.index = Some(index);
        self.index_key = Some(key);
        Ok(())
    }

    /// The left table is already available either as a required build or
    /// as the plan's VALUES. Never pull an extra child to obtain a hint.
    #[cfg(feature = "text")]
    fn restrict_text(&self, ctx: &Arc<Ctx>, children: &mut [Operator]) -> Result<()> {
        if self.mode != Mode::Inner || !ctx.opt.text_subject_pushdown {
            return Ok(());
        }
        let [left, right] = children else {
            return Ok(());
        };
        let super::State::Text(text) = &mut right.state else {
            return Ok(());
        };
        let input = match &left.state {
            super::State::Values { table, .. } => table,
            super::State::SharedValues { table, .. } => table.as_ref(),
            _ if self.probe_side == 1 && self.counting && ctx.spill.is_none() => {
                let Some(build) = &self.build else {
                    return Ok(());
                };
                &build.table
            }
            _ => return Ok(()),
        };
        if let Some(n) = text.restrict(ctx, input)?
            && !ctx.should_redact_plan()
        {
            right.info.description.push_str(&format!(
                " [searched the {n} subjects of the join's left side]"
            ));
        }
        Ok(())
    }

    fn ensure_probe(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        cap: usize,
    ) -> Result<bool> {
        if self.probe.as_ref().is_some_and(|b| self.row < b.table.len) {
            return Ok(true);
        }
        self.set_probe(None);
        self.advance();
        self.row = 0;
        #[cfg(feature = "text")]
        if self.probe_side == 1 && children[1].rows == 0 {
            self.restrict_text(ctx, children)?;
        }
        let next = children[self.probe_side].next(ctx, options, cap)?;
        self.set_probe(next);
        Ok(self.probe.is_some())
    }

    fn build(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
    ) -> Result<()> {
        #[cfg(feature = "text")]
        if self.probe_side == 0 {
            self.restrict_text(ctx, children)?;
        }
        let child = &mut children[1 - self.probe_side];
        let mut build = Buffer::new(ctx, &child.vars, 0)?;
        // A query that may spill keeps the build input to half the room it had, so that
        // the probe batches and the output still fit when the join must partition.
        let threshold = ctx
            .spill
            .is_some()
            .then(|| (ctx.memory_room() / 2).max(super::joinspill::MIN_BUDGET));
        // The most the input's operators took above what the query held before, while
        // making one batch, as the ledger's peak shows when it rises.
        let mut demand = 0u64;
        loop {
            let (live, peak) = (ctx.live_bytes(), ctx.mem_peak());
            let Some(batch) = child.next(ctx, options, options.batch_rows)? else {
                break;
            };
            let raised = ctx.mem_peak();
            if raised > peak {
                demand = demand.max(raised - live);
            }
            let n = batch.table.len;
            let held = batch.charge.bytes();
            // The next batch, and what the input's operators hold to make it.
            let next_batch = super::capacity_bytes(&batch.table)
                .saturating_mul(4)
                .max(demand.saturating_sub(held));
            let grown = threshold.filter(|&threshold| {
                build
                    .charge
                    .bytes()
                    .saturating_add(super::capacity_bytes(&batch.table))
                    > threshold
                    && build.table.len > 0
            });
            let appended = match grown {
                Some(threshold) => Err(ctx.memory_exceeded(threshold)),
                None => merge::append(ctx, &mut build, &batch.table, 0..n),
            };
            match appended {
                // The build also spills when what else the query holds leaves less than a
                // quarter of the room it had, or less than a few of the input's batches, so
                // that the input can still give its next batch.
                Ok(()) => {
                    if let Some(threshold) = threshold
                        && ctx.memory_room() < (threshold / 2).max(next_batch)
                    {
                        let error = ctx.memory_exceeded(threshold);
                        return self.start_spill(ctx, children, options, build, None, error);
                    }
                }
                Err(error) if spills(ctx, &error) => {
                    return self.start_spill(ctx, children, options, build, Some(batch), error);
                }
                Err(error) => return Err(error),
            }
        }
        // Keep spill partitioning generic. Once the entire build fits,
        // a resumable equality probe can prune the oversized product.
        if let Some(JoinKey::Equality(p, b)) = self.index_key.take() {
            let (result, refused) =
                ctx.optional_eval(|| EqualityIndex::lexical(ctx, &build.table, b, p));
            match result {
                Ok(Some(index)) => {
                    self.equality = Some((p, b));
                    self.equality_index = Some(index);
                    self.build = Some(build);
                    return Ok(());
                }
                Err(e) if !refused || !crate::sparql::ctx::is_memory_refusal(&e) => return Err(e),
                _ => {}
            }
        }
        if self.equality.is_some() || self.range.is_some() {
            if let Err(error) = self.index_condition(ctx, &build.table) {
                if spills(ctx, &error) {
                    return self.start_spill(ctx, children, options, build, None, error);
                }
                return Err(error);
            }
            self.build = Some(build);
            return Ok(());
        }
        // Select the hash key: for scoped MINUS, combine the always-bound active-graph
        // scope column with any fully bound user shared columns so rows neither collide
        // across disjoint graphs nor pile into one bucket inside a single large graph.
        let Some(key) = self.select_build_key(ctx, &build.table)? else {
            self.build = Some(build);
            return Ok(());
        };
        if build.table.len > 1 {
            match self.build_index(ctx, &build.table, key) {
                Ok(()) => {}
                Err(error) if spills(ctx, &error) => {
                    return self.start_spill(ctx, children, options, build, None, error);
                }
                Err(error) => return Err(error),
            }
        }
        self.build = Some(build);
        Ok(())
    }

    /// The same candidate index is valid for a whole input or a single build chunk.
    pub(super) fn index_condition(&mut self, ctx: &Ctx, build: &Table) -> Result<()> {
        if let Some((p, b)) = self.equality {
            let witness = self.expression.as_ref().filter(|_| self.witness);
            self.equality_index = Some(EqualityIndex::new(ctx, build, b, p, witness)?);
        } else if let Some(spec) = &self.range {
            self.range_index = RangeIndex::new(ctx, build, &self.probe_vars, spec)?;
        }
        Ok(())
    }

    /// Use every certainly bound shared column. A complete build can prove
    /// additional columns bound. A spill must also cover batches still to come.
    fn tuple_key(&self, ctx: &Ctx, complete: Option<&Table>) -> Result<Option<JoinKey>> {
        if self.shared.len() < 2 && self.minus_skip.is_none() {
            return Ok(None);
        }
        let mut probe_cols = Vec::new();
        let mut build_cols = Vec::new();
        for (i, &(p, b)) in self.shared.iter().enumerate() {
            let scope = self.minus_skip == Some(i);
            if !scope && !self.probe_certain[i] {
                continue;
            }
            if !scope && !self.build_certain[i] {
                let Some(table) = complete else { continue };
                let mut bound = true;
                for chunk in table.cols[b].chunks(4096) {
                    ctx.check()?;
                    if chunk.iter().any(|id| id.is_undef()) {
                        bound = false;
                        break;
                    }
                }
                if !bound {
                    continue;
                }
            }
            probe_cols.push(p);
            build_cols.push(b);
        }
        Ok(match probe_cols.len() {
            0 => None,
            1 => Some(JoinKey::Single(probe_cols[0], build_cols[0])),
            _ => Some(JoinKey::Composite {
                probe_cols,
                build_cols,
            }),
        })
    }

    pub(crate) fn select_build_key(&self, ctx: &Ctx, table: &Table) -> Result<Option<JoinKey>> {
        if let Some(key) = self.tuple_key(ctx, Some(table))? {
            return Ok(Some(key));
        }
        Ok(self
            .key_column(ctx, table)?
            .map(|(p, b)| JoinKey::Single(p, b)))
    }

    pub(crate) fn select_spill_key(
        &self,
        ctx: &Ctx,
        build: &Table,
        pending: Option<&Table>,
    ) -> Result<Option<JoinKey>> {
        if let Some(key) = self.tuple_key(ctx, None)? {
            return Ok(Some(key));
        }
        let key = match self.key_column(ctx, build)? {
            Some(key) => Some(key),
            None => match pending {
                Some(pending) => self.key_column(ctx, pending)?,
                None => None,
            },
        };
        Ok(key.map(|(p, b)| JoinKey::Single(p, b)))
    }

    /// The shared column to key on: the one that `table`, a build table, leaves unbound
    /// least often, as (probe column, build column), unless every row leaves each
    /// shared column unbound.
    pub(super) fn key_column(&self, ctx: &Ctx, table: &Table) -> Result<Option<(usize, usize)>> {
        let mut best: Option<((usize, usize), usize)> = None;
        for &(p, b) in &self.preferred {
            ctx.check()?;
            let certain = self
                .shared
                .iter()
                .zip(&self.build_certain)
                .any(|(&(_, col), &certain)| col == b && certain);
            let n = if certain {
                0
            } else {
                crate::sparql::join::hash::unbound_count(ctx, &table.cols[b])?
            };
            if n < table.len && best.is_none_or(|(_, m)| n < m) {
                best = Some(((p, b), n));
            }
            if n == 0 {
                break;
            }
        }
        Ok(best.map(|(key, _)| key))
    }

    /// Partition the build input to disk: the rows read so far in `build`, the batch
    /// `pending` that did not fit, and the rest of the input.
    fn start_spill(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        build: Buffer,
        pending: Option<Buffer>,
        error: Error,
    ) -> Result<()> {
        self.clear_index();
        // The rows read so far choose the key. A first batch that did not fit has no
        // rows before it, and build rows that leave every shared column unbound select
        // nothing, so the pending batch chooses the key then.
        let key = if let Some((probe, build)) = self.equality {
            JoinKey::Equality(probe, build)
        } else {
            self.select_spill_key(ctx, &build.table, pending.as_ref().map(|b| &b.table))?
                .unwrap_or(JoinKey::Blocks)
        };
        let child = &mut children[1 - self.probe_side];
        let spill = JoinSpill::start(ctx, self, key, build, pending, child, options, error)?;
        self.spill = Some(spill);
        Ok(())
    }

    fn advance(&mut self) {
        self.row += 1;
        self.offset = 0;
        self.matched = false;
    }

    /// The kernel's view of the current probe batch against the build table.
    fn join(&self) -> Join<'_> {
        Join {
            mode: self.mode,
            probe: &self.probe.as_ref().expect("available probe").table,
            build: &self.build.as_ref().expect("captured build").table,
            shared: &self.shared,
            index: self.index.as_ref(),
            members: self.members.as_ref(),
            probe_key_cols: self.index_key.as_ref().and_then(JoinKey::probe_cols),
            equality: self
                .equality
                .map(|(p, _)| p)
                .zip(self.equality_index.as_ref()),
            minus_skip: self.minus_skip,
            range: self.range_index.as_ref(),
        }
    }

    /// Where the probe stands in the current batch, for the kernel to resume from.
    fn at(&self) -> Probe {
        Probe {
            row: self.row,
            end: self.probe.as_ref().expect("available probe").table.len,
            offset: self.offset,
            matched: self.matched,
        }
    }

    fn resume(&mut self, at: Probe) {
        self.row = at.row;
        self.offset = at.offset;
        self.matched = at.matched;
    }

    /// Inner and OPTIONAL joins without a condition: the pairs of the current probe
    /// batch from the current row, at most `room` of them. An unmatched OPTIONAL row
    /// pairs with [`NO_ROW`].
    pub(super) fn pairs(
        &mut self,
        ctx: &Ctx,
        room: usize,
        lp: &mut Vec<u32>,
        rp: &mut Vec<u32>,
    ) -> Result<()> {
        let mut at = self.at();
        self.join().pairs(ctx, &mut at, room, lp, rp)?;
        self.resume(at);
        Ok(())
    }

    /// OPTIONAL with a condition: collect the compatible pairs of a chunk of probe rows,
    /// test the condition on their merged rows at once, then keep the pairs that pass and
    /// extend each finished row that none of its pairs passed.
    pub(super) fn condition(
        &mut self,
        ctx: &Ctx,
        vars: &[VarId],
        room: usize,
        lp: &mut Vec<u32>,
        rp: &mut Vec<u32>,
    ) -> Result<()> {
        let mut at = self.at();
        let expression = self.expression.as_ref().expect("a join condition");
        self.join().condition(
            ctx,
            &mut at,
            &self.columns,
            vars,
            expression,
            room,
            lp,
            rp,
            None,
        )?;
        self.resume(at);
        Ok(())
    }

    /// Semi, anti and MINUS joins: the probe rows that pass, at most `room` of them. A
    /// row passes a semi join when a build row matches it, and the others when none does.
    /// A deferred join lists the rows that a build row matches.
    pub(super) fn filter(&mut self, ctx: &Ctx, room: usize, lp: &mut Vec<u32>) -> Result<()> {
        let mut at = self.at();
        self.join().filter(ctx, &mut at, room, self.deferred, lp)?;
        self.resume(at);
        Ok(())
    }

    /// Release exhausted input and join state while keeping the operator's metadata.
    /// Parents that spill can use this room for their remaining passes.
    pub(super) fn release_working_sets(&mut self) {
        self.clear_index();
        self.build = None;
        self.set_probe(None);
        self.spill = None;
    }

    /// An unstarted inner join or enabled half join can count its
    /// matches directly when no condition needs the merged rows.
    pub(super) fn counts_rows(&self, ctx: &Ctx) -> bool {
        (self.mode == Mode::Inner
            || (ctx.opt.keyset_half_count && matches!(self.mode, Mode::Semi | Mode::Anti)))
            && self.expression.is_none()
            && self.equality.is_none()
            && self.range.is_none()
            && !self.deferred
            && self.build.is_none()
            && self.probe.is_none()
            && self.spill.is_none()
    }

    /// Count inner multiplicities directly, including spilled partitions.
    /// A half join needs only the number of passing rows in each batch.
    pub(super) fn count(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        vars: &[VarId],
        cap: usize,
    ) -> Result<u64> {
        debug_assert!(self.counts_rows(ctx));
        self.counting = self.mode == Mode::Inner;
        // Read the left child first even when it is the smaller build side.
        if self.probe_side == 0 && !self.ensure_probe(ctx, children, options, cap)? {
            children[1].mark_skipped(crate::sparql::exec::LEFT_EMPTY);
            return Ok(0);
        }
        self.build(ctx, children, options)?;
        if self.probe_side == 1 && children[0].rows == 0 {
            children[1].mark_skipped(crate::sparql::exec::LEFT_EMPTY);
            self.release_working_sets();
            return Ok(0);
        }
        let mut count = 0u64;
        if self.counting {
            if let Some(mut spill) = self.spill.take() {
                let result = spill.count(self, ctx, children, options);
                self.spill = Some(spill);
                return result;
            }
            while self.ensure_probe(ctx, children, options, cap)? {
                count = crate::sparql::join::add_product(count, self.count_batch(ctx)?, 1)?;
                self.set_probe(None);
            }
            self.release_working_sets();
            return Ok(count);
        }
        if self.spill.is_some() {
            while let Some(batch) = self.next(ctx, children, options, vars, cap)? {
                count = crate::sparql::join::add_product(count, batch.table.len as u64, 1)?;
            }
            return Ok(count);
        }
        let mut scratch = OwnedCharge::new(ctx, 0)?;
        let mut lp: Vec<u32> = Vec::new();
        while self.ensure_probe(ctx, children, options, cap)? {
            ctx.check()?;
            let rows = self.probe.as_ref().expect("available probe").table.len - self.row;
            if lp.capacity() < rows {
                // the old scratch is freed before the new one is admitted
                lp = Vec::new();
                scratch.resize(0)?;
                scratch.resize(rows as u64 * 4)?;
                lp.reserve_exact(rows);
                scratch.resize(lp.capacity() as u64 * 4)?;
            }
            lp.clear();
            self.filter(ctx, rows, &mut lp)?;
            count = crate::sparql::join::add_product(count, lp.len() as u64, 1)?;
        }
        drop(lp);
        drop(scratch);
        self.release_working_sets();
        Ok(count)
    }

    pub(super) fn count_batch(&self, ctx: &Ctx) -> Result<u64> {
        let join = self.join();
        match &self.counts {
            Some(counts) => counts.probe(ctx, join.probe, join.build, join.shared),
            None => join.count(ctx),
        }
    }

    /// Whether [`Self::count_by_key_set`] counts this join: [`Self::counts_rows`], on one
    /// shared variable that is the build input's only column, with the probe input
    /// streamed.
    pub(super) fn counts_by_key_set(&self, ctx: &Ctx, children: &[Operator]) -> bool {
        self.mode != Mode::Inner
            && self.counts_rows(ctx)
            && self.probe_side == 0
            && self.shared.len() == 1
            && children[1].vars.len() == 1
            && children[1].vars[0] == self.build_vars[self.shared[0].1]
    }

    /// The rows of this semi-join or anti-join, counted against a set of the build
    /// input's keys without an index of build rows. The set is charged by its allocation,
    /// and a growth admits its old table and its new one together before it allocates
    /// (see [`crate::sparql::charged`]). In a query that may spill the set keeps to the
    /// half of the room that [`Self::build`] keeps to. A build input that outgrows that
    /// room hands the keys read so far, one row per distinct key, and the batch that did
    /// not fit to the partitioned join ([`Self::count_spilled_keys`]), whose rows are then
    /// counted, which is exact since a semi-join or anti-join decides a probe row by
    /// whether any build row matches it. A probe row passes a semi-join when the set holds
    /// its key, or when its key is unbound or some build row leaves the key unbound, since
    /// such rows are compatible with every row of the other side, and an anti-join keeps
    /// the other probe rows. The probe keys are looked up in chunks of [`PROBE_CHUNK`],
    /// with a check for cancellation between them. As in [`Self::next`], the build input
    /// is read only once the probe input has a row.
    pub(super) fn count_by_key_set(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        vars: &[VarId],
        cap: usize,
    ) -> Result<u64> {
        debug_assert!(self.counts_by_key_set(ctx, children));
        if !self.ensure_probe(ctx, children, options, cap)? {
            return Ok(0);
        }
        let build_var = children[1].vars[0];
        let probe_var = self.probe_vars[self.shared[0].0];
        let threshold = ctx
            .spill
            .is_some()
            .then(|| (ctx.memory_room() / 2).max(super::joinspill::MIN_BUDGET));
        let mut set: KeySet = Charged::empty(OwnedCharge::new(ctx, 0)?)?;
        let mut build_rows = 0usize;
        let mut unbound = false;
        while let Some(batch) = children[1].next(ctx, options, options.batch_rows)? {
            ctx.check()?;
            let t = &batch.table;
            build_rows = build_rows.saturating_add(t.len);
            ctx.check_rows(build_rows)?;
            let Some(c) = t.col_of(build_var) else {
                unbound |= t.len > 0;
                continue;
            };
            let growth = set.growth(t.len);
            let grown = match threshold {
                Some(threshold)
                    if growth > 0
                        && !set.is_empty()
                        && set.bytes().saturating_add(growth) > threshold =>
                {
                    Err(ctx.memory_exceeded(threshold))
                }
                _ => set.reserve(t.len),
            };
            if let Err(error) = grown {
                if !spills(ctx, &error) {
                    return Err(error);
                }
                return self.count_spilled_keys(
                    ctx, children, options, vars, cap, set, unbound, batch, error,
                );
            }
            for (i, k) in t.cols[c][..t.len].iter().enumerate() {
                if i.is_multiple_of(4096) {
                    ctx.check()?;
                }
                if k.is_undef() {
                    unbound = true;
                } else {
                    set.insert_reserved(k.0);
                }
            }
        }
        let (mut rows, mut matched) = (0u64, 0u64);
        while self.ensure_probe(ctx, children, options, cap)? {
            ctx.check()?;
            let t = &self.probe.as_ref().expect("available probe").table;
            let at = self.row;
            let n = (t.len - at) as u64;
            rows += n;
            matched += if build_rows == 0 {
                0
            } else if unbound {
                n
            } else {
                match t.col_of(probe_var) {
                    // every probe row leaves the key unbound
                    None => n,
                    Some(c) => {
                        let mut m = 0u64;
                        for (i, keys) in t.cols[c][at..t.len].chunks(PROBE_CHUNK).enumerate() {
                            if i > 0 {
                                ctx.check()?;
                            }
                            m += keys
                                .iter()
                                .filter(|k| k.is_undef() || set.contains(&k.0))
                                .count() as u64;
                        }
                        m
                    }
                }
            };
            self.row = t.len;
        }
        drop(set);
        self.release_working_sets();
        Ok(if self.mode == Mode::Anti {
            rows - matched
        } else {
            matched
        })
    }

    /// The count of [`Self::count_by_key_set`] once its set outgrew its room: the distinct
    /// keys of `set`, and an unbound row when `unbound`, go to the partitions in chunks of
    /// one buffer of [`KEY_CHUNK`] rows, admitted before it is filled, and the set is freed
    /// before the batch `pending` and the rest of the build input are partitioned. The
    /// partition key is chosen as [`Self::start_spill`] chooses it, from the keys read so
    /// far or, when they are all unbound, from `pending`.
    #[allow(clippy::too_many_arguments)]
    fn count_spilled_keys(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        vars: &[VarId],
        cap: usize,
        set: KeySet,
        unbound: bool,
        pending: Buffer,
        error: Error,
    ) -> Result<u64> {
        let build_var = children[1].vars[0];
        let mut sample = Table::new(vec![build_var]);
        if let Some(&k) = set.iter().next() {
            sample.cols[0].push(Id(k));
            sample.len = 1;
        } else if unbound {
            sample.cols[0].push(Id::UNDEF);
            sample.len = 1;
        }
        self.clear_index();
        let Some(key) = self.select_spill_key(ctx, &sample, Some(&pending.table))? else {
            return Err(error);
        };
        drop(sample);
        let held = set.bytes();
        let rows = (set.len() as u64).saturating_mul(2);
        let feed = move |route: &mut dyn FnMut(&Table) -> Result<()>| -> Result<()> {
            let total_keys = set.len() + usize::from(unbound);
            let mut cap = total_keys.clamp(1, KEY_CHUNK);
            let mut chunk = loop {
                match Buffer::new(ctx, &[build_var], cap) {
                    Ok(buf) => break buf,
                    Err(_) if cap > 1 => cap /= 2,
                    Err(e) => return Err(e),
                }
            };
            {
                let mut keys = set
                    .iter()
                    .map(|&k| Id(k))
                    .chain(unbound.then_some(Id::UNDEF));
                loop {
                    ctx.check()?;
                    let col = &mut chunk.table.cols[0];
                    col.clear();
                    col.extend(keys.by_ref().take(cap));
                    chunk.table.len = col.len();
                    if chunk.table.len == 0 {
                        break;
                    }
                    route(&chunk.table)?;
                }
            }
            drop(chunk);
            drop(set);
            Ok(())
        };
        let child = &mut children[1 - self.probe_side];
        let spill = JoinSpill::start_from(
            ctx,
            self,
            key,
            held,
            rows,
            feed,
            Some(pending),
            child,
            options,
            error,
        )?;
        self.spill = Some(spill);
        let mut count = 0u64;
        while let Some(out) = self.next(ctx, children, options, vars, cap)? {
            count += out.table.len as u64;
        }
        Ok(count)
    }

    /// Fetch the next left batch when optional-probe is active and either probe its bound
    /// distinct keys into `self.build`, or fall back to full `self.build()` if an `UNDEF`
    /// key appears or cumulative keys exceed the break-even threshold.
    ///
    /// Returns `Ok(true)` if a probe batch and matching build table are ready to join,
    /// `Ok(false)` if the left input is exhausted or the fallback started a spill (caller
    /// must flush any already-accumulated output before entering `self.spill`).
    fn prepare_optional_probe_batch(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        cap: usize,
    ) -> Result<bool> {
        if self.probe.as_ref().is_some_and(|b| self.row < b.table.len) {
            return Ok(true);
        }
        // Release the previous batch's probe and per-batch probed right table first so
        // retained memory stays bounded to one batch at a time.
        self.set_probe(None);
        self.clear_index();
        self.build = None;
        self.row = 0;
        self.offset = 0;
        self.matched = false;
        let Some(probe_buf) = children[self.probe_side].next(ctx, options, cap)? else {
            return Ok(false);
        };
        let (probe_key_col, build_key_col, max_keys, already_probed) = {
            let st = self.opt_probe.as_ref().expect("active optional probe");
            (
                st.probe_key_col,
                st.build_key_col,
                st.plan.max_keys,
                st.probed_keys,
            )
        };
        let key_col = &probe_buf.table.cols[probe_key_col];
        let has_undef = key_col[..probe_buf.table.len].iter().any(|x| x.is_undef());
        if has_undef {
            self.opt_probe = None;
            self.set_probe(Some(probe_buf));
            self.build(ctx, children, options)?;
            return Ok(self.spill.is_none());
        }
        ctx.check()?;
        let key_bytes = crate::sparql::ctx::table_bytes(probe_buf.table.len, 1);
        let key_charge = ctx.charge(key_bytes)?;
        let mut keys: Vec<u64> = Vec::with_capacity(probe_buf.table.len);
        keys.extend(key_col[..probe_buf.table.len].iter().map(|x| x.0));
        if probe_buf.table.sorted.first() != Some(&self.probe_vars[probe_key_col]) {
            keys.sort_unstable();
        }
        keys.dedup();
        let new_total = already_probed.saturating_add(keys.len());
        if new_total > max_keys {
            drop(keys);
            drop(key_charge);
            self.opt_probe = None;
            self.set_probe(Some(probe_buf));
            self.build(ctx, children, options)?;
            return Ok(self.spill.is_none());
        }
        let start = Instant::now();
        let (probed_table, charge) = {
            let st = self.opt_probe.as_mut().expect("active optional probe");
            match st.plan.probe_keys(ctx, &keys, &mut st.stats) {
                Ok(pair) => pair,
                Err(error) if spills(ctx, &error) => {
                    drop(keys);
                    drop(key_charge);
                    self.opt_probe = None;
                    self.set_probe(Some(probe_buf));
                    self.build(ctx, children, options)?;
                    return Ok(self.spill.is_none());
                }
                Err(error) => return Err(error),
            }
        };
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        drop(keys);
        drop(key_charge);
        let matched = probed_table.len;
        let probed_buf = Buffer {
            table: probed_table,
            charge,
        };
        if probed_buf.table.len > 1 {
            match self.build_index(
                ctx,
                &probed_buf.table,
                JoinKey::Single(probe_key_col, build_key_col),
            ) {
                Ok(()) => {}
                Err(error) if spills(ctx, &error) => {
                    drop(probed_buf);
                    self.opt_probe = None;
                    self.set_probe(Some(probe_buf));
                    self.build(ctx, children, options)?;
                    return Ok(self.spill.is_none());
                }
                Err(error) => return Err(error),
            }
        }
        if let Some(st) = self.opt_probe.as_mut() {
            st.probed_keys = new_total;
            st.matched_rows = st.matched_rows.saturating_add(matched);
            st.time_ms += elapsed_ms;
            st.used = true;
        }
        self.build = Some(probed_buf);
        self.set_probe(Some(probe_buf));
        Ok(true)
    }

    pub(super) fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        vars: &[VarId],
        cap: usize,
    ) -> Result<Option<Buffer>> {
        if let Some(mut spill) = self.spill.take() {
            let batch = spill.next(self, ctx, children, options, vars, cap);
            self.spill = Some(spill);
            return batch;
        }
        if self.opt_probe.is_some() {
            if !self.prepare_optional_probe_batch(ctx, children, options, cap)? {
                if self.spill.is_some() {
                    return self.next(ctx, children, options, vars, cap);
                }
                return Ok(None);
            }
        } else {
            if !self.ensure_probe(ctx, children, options, cap)? {
                return Ok(None);
            }
            if self.build.is_none() && self.spill.is_none() {
                self.build(ctx, children, options)?;
                if self.spill.is_some() {
                    return self.next(ctx, children, options, vars, cap);
                }
            }
        }
        let mut output = Buffer::new(ctx, vars, cap)?;
        let _pairs = ctx.charge(cap as u64 * 8 + ctx.nvars() as u64 * 16 + 256)?;
        let mut lp: Vec<u32> = Vec::with_capacity(cap);
        let mut rp: Vec<u32> = Vec::with_capacity(cap);
        while output.table.len < cap {
            ctx.check()?;
            if self.opt_probe.is_some() {
                if !self.prepare_optional_probe_batch(ctx, children, options, cap)? {
                    break;
                }
            } else if !self.ensure_probe(ctx, children, options, cap)? {
                break;
            }
            let room = cap - output.table.len;
            lp.clear();
            rp.clear();
            match self.mode {
                Mode::Semi | Mode::Anti | Mode::Minus => self.filter(ctx, room, &mut lp)?,
                Mode::Optional | Mode::Inner if self.expression.is_some() => {
                    self.condition(ctx, vars, room, &mut lp, &mut rp)?
                }
                Mode::Inner | Mode::Optional => self.pairs(ctx, room, &mut lp, &mut rp)?,
            }
            let probe = &self.probe.as_ref().expect("available probe").table;
            let build = &self.build.as_ref().expect("captured build").table;
            if rp.is_empty() && !lp.is_empty() {
                // Rows of the probe input alone.
                rp.resize(lp.len(), NO_ROW);
            }
            gather(&mut output.table, &self.columns, probe, build, &lp, &rp);
        }
        output.reconcile()?;
        if output.table.is_empty() && self.spill.is_some() {
            return self.next(ctx, children, options, vars, cap);
        }
        Ok((!output.table.is_empty()).then_some(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn hash_join_uses_build_certainty_and_gathers_bound_probe_columns() {
        let store = Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let vars = vec![ctx.var("key"), ctx.var("shared")];
        let [a, b, c] = [1, 2, 3].map(|n| Id::from_i64(n).unwrap());
        let mut probe = Table::new(vars.clone());
        probe.push_row(&[a, Id::UNDEF]);
        probe.push_row(&[c, a]);
        let mut build = Table::new(vars.clone());
        build.push_row(&[a, b]);
        build.push_row(&[b, Id::UNDEF]);
        let mut left = Node::leaf(
            Kind::Values(probe.clone()),
            vars.clone(),
            2.0,
            String::new(),
        );
        left.certain = vec![vars[0]];
        let mut right = Node::leaf(
            Kind::Values(build.clone()),
            vars.clone(),
            2.0,
            String::new(),
        );
        right.certain = vec![vars[0]];
        let mut node = Node::leaf(
            Kind::LeftJoin { expr: None },
            vars.clone(),
            2.0,
            String::new(),
        );
        node.children = vec![left, right];
        let mut binary = Binary::new(&ctx, &node, false).unwrap();

        assert_eq!(binary.build_certain, [true, false]);
        assert_eq!(binary.columns, [(Some(0), None), (Some(1), Some(1))]);
        let key = binary.select_build_key(&ctx, &build).unwrap().unwrap();
        assert_eq!(key, JoinKey::Single(0, 0));
        binary.build_index(&ctx, &build, key).unwrap();
        let index = binary.index.as_ref().unwrap();
        assert_eq!(index.keyed(a), &[0]);
        assert!(index.unbound().is_empty());

        binary
            .build_index(&ctx, &build, JoinKey::Single(1, 1))
            .unwrap();
        assert_eq!(binary.index.as_ref().unwrap().unbound(), &[1]);

        let mut out = Table::new(vars);
        gather(
            &mut out,
            &binary.columns,
            &probe,
            &build,
            &[0, 1],
            &[0, NO_ROW],
        );
        assert_eq!(out.row(0), [a, b]);
        assert_eq!(out.row(1), [c, a]);
    }
}
