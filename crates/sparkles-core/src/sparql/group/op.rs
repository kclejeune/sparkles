//! The grouping operator: it assigns each input row the slot of its group through a hash
//! table on the keys, in order of first appearance, and hands the rows to one
//! accumulator per aggregate a batch at a time.
//!
//! The operator has two strategies. When every aggregate keeps running state, rows may
//! arrive in any number of batches, and a grouping that may spill does so in passes
//! (X08 §6.5). Once the groups of a pass hold half the memory the query had when the
//! grouping started, or a new group does not fit, the pass takes no new groups. Rows of
//! groups it already holds are still aggregated, and rows of other groups are written in
//! input order to one of [`PARTITIONS`] spill files chosen by a hash of their keys.
//! After the pass's groups are output and freed, each file is read by a pass of its own,
//! which partitions what it passes on with another hash. Every row of a group lands in
//! the same pass, in input order, so each aggregate sees exactly the rows it would see
//! in memory, and each pass takes at least one group. If a subtotal runs out of
//! space, that accumulator keeps its prefix and spills its remaining evaluated
//! arguments. Each prefix is resumed in arrival order before its result is emitted.
//!
//! When an aggregate needs its group's rows, such as FOLD, a registered aggregate or a
//! custom aggregate other than ARQ's statistics, the operator is built over whole groups
//! and given one batch that holds every row of each of its groups. The eager executor
//! gives it its whole input, and the cursor the finished groups of an input ordered on
//! the keys. The operator then indexes the rows of each slot once for the aggregates
//! that read them.

use super::acc::{
    Accumulator, Arg, Batch, Concat, Distinct, RowIndex, Rows, Running,
    finish_compact_double_sum_raw, finish_compact_int_sum_raw,
};
use super::deferred::{Deferred, subtotal};
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::sparql::charged::{Charged, IdBuildHasher, Rows as GroupKeys};
use crate::sparql::ctx::{Charge, Ctx, RetainedCharge};
use crate::sparql::exec::{
    AggState, DirectScratch, ScratchAdmit, SumAcc, SumAdmit, stat_aggregate,
};
use crate::sparql::expr::Expr;
use crate::sparql::exprcache::Report as ExprReport;
use crate::sparql::plan::Agg;
use crate::sparql::table::{Table, VarId};
use crate::spill::{QuerySpill, SpillKind, SpillReader, SpillRun, SpillWriter};
use oxsdatatypes::Double;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use spargebra::algebra::AggregateFunction;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Whether an aggregate keeps running state: COUNT(*), COUNT(DISTINCT *), or COUNT,
/// SUM, AVG, MIN, MAX, SAMPLE, GROUP_CONCAT or an ARQ statistics aggregate of an
/// expression, with or without DISTINCT. FOLD orders its group's rows and registered
/// aggregates run one group's accumulator at a time, so both need their group's rows,
/// and so do the other custom aggregates. With the `incremental_group` optimization off,
/// every aggregate reads its group's rows, which keeps the per-group kernel as an
/// independent check of the running states.
pub(crate) fn running(ctx: &Ctx, agg: &Agg) -> bool {
    ctx.opt.incremental_group && admitted(agg)
}

fn admitted(agg: &Agg) -> bool {
    agg.registered.is_none()
        && agg.fold.is_none()
        && match &agg.expr {
            None => matches!(agg.func, AggregateFunction::Count),
            Some(_) => {
                matches!(
                    agg.func,
                    AggregateFunction::Count
                        | AggregateFunction::Sum
                        | AggregateFunction::Avg
                        | AggregateFunction::Min
                        | AggregateFunction::Max
                        | AggregateFunction::Sample
                        | AggregateFunction::GroupConcat { .. }
                ) || stat_aggregate(&agg.func).is_some()
            }
        }
}

/// Whether every aggregate keeps running state, so that the grouping takes its rows in
/// any batches.
pub(crate) fn hashable(ctx: &Ctx, aggs: &[(VarId, Agg)]) -> bool {
    aggs.iter().all(|(_, agg)| running(ctx, agg))
}

// A commutative accumulator can still observe input order through its
// argument, for example when only the first se:cacheRm() removes an entry.
fn observable_argument(ctx: &Ctx, agg: &Agg) -> bool {
    agg.fold.is_none()
        && agg.registered.is_none()
        && agg.expr.as_ref().is_some_and(|expr| {
            !matches!(expr, Expr::Var(_))
                && crate::sparql::exprcache::observable(ctx, expr).is_some()
        })
}

/// Whether an aggregate's result is the same whatever the order of its group's rows, as
/// SPARQL defines it: COUNT, SUM, AVG, MIN and MAX, with or without DISTINCT, when they
/// keep running state. GROUP_CONCAT joins its values in row order and SAMPLE keeps the
/// first value, so they depend on it, and the ARQ statistics aggregates are left with
/// them. A sum of doubles or floats in another order may round differently in its last
/// bits, and MIN or MAX keeps the first of values that compare equal, which SPARQL leaves
/// open as well.
pub(crate) fn order_free(ctx: &Ctx, agg: &Agg) -> bool {
    running(ctx, agg)
        && !observable_argument(ctx, agg)
        && matches!(
            agg.func,
            AggregateFunction::Count
                | AggregateFunction::Sum
                | AggregateFunction::Avg
                | AggregateFunction::Min
                | AggregateFunction::Max
        )
}

/// Fill an aggregate's already admitted argument column directly for an
/// inline integer scale. A non-inline result, promotion or unbound input
/// discards the partial column before the ordinary evaluator takes over.
/// Neither operand can have effects or intern terms on the direct path.
pub(super) fn compute_column(
    ctx: &Ctx,
    table: &Table,
    expr: &Expr,
    report: &mut ExprReport,
) -> Result<Vec<Id>> {
    if let Expr::Arith(a, b, crate::sparql::expr::ArithOp::Mul) = expr
        && let (Expr::Var(var), factor) | (factor, Expr::Var(var)) = (&**a, &**b)
        && let Some(scale) = factor.const_id().filter(|id| id.tag() == Tag::Int)
        && let Some(column) = table.vars.iter().rposition(|v| v == var)
    {
        let scale = scale.as_i64();
        let mut out = Vec::with_capacity(table.len);
        'input: for chunk in table.cols[column].chunks(4096) {
            ctx.check()?;
            for &id in chunk {
                if id.tag() != Tag::Int {
                    break 'input;
                }
                let Some(product) = id.as_i64().checked_mul(scale).and_then(Id::from_i64) else {
                    break 'input;
                };
                out.push(product);
            }
        }
        if out.len() == table.len {
            ctx.check()?;
            return Ok(out);
        }
    }
    crate::sparql::exec::compute_column(ctx, table, expr, report)
}

/// Where an aggregate's argument comes from in an input batch.
pub(super) enum Source {
    Star,
    Column(Option<usize>),
    Expr(Expr),
    /// An argument that the aggregate evaluates itself from its group's rows
    Rows,
}

/// Groups found by their keys, in order of first appearance.
pub(super) enum Index {
    One(std::collections::HashMap<Id, u32, IdBuildHasher>),
    Many(FxHashMap<Box<[Id]>, u32>),
}

impl Index {
    pub(super) fn new(keys: usize) -> Self {
        if keys == 1 {
            Index::One(Default::default())
        } else {
            Index::Many(Default::default())
        }
    }
}

/// The slot of a row whose group this pass does not hold.
const PASSED: u32 = u32::MAX;
/// The spill files one pass divides the rows it passes on among.
pub(crate) const PARTITIONS: usize = 16;
/// The least state a pass holds before it takes no new groups.
const MIN_PASS_BYTES: u64 = 256 << 10;
/// The most rows an accumulator that keeps running state folds before its growth is
/// charged.
pub(super) const CHUNK_ROWS: usize = 65_536;
/// The least step by which the retained charge of the group state grows.
pub(super) const RETAIN_STEP: u64 = 64 << 10;

/// How an eager grouping enforces output limits while groups are inserted.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EagerCheck {
    /// Cursor / non-eager grouping: check `max_rows` only.
    Off,
    /// Eager precomputed sequential fallback while `expr_scratch` is held: enforce
    /// `max_rows` and `max_rows_produced` as groups are inserted, and defer the memory
    /// half of `check_output` until after expression scratch drops.
    RowsOnly,
    /// Full eager grouping: enforce row limits on insert and periodic `check_output`.
    Full,
}

pub(crate) struct Grouping {
    keys: Vec<Option<usize>>,
    sources: Vec<Source>,
    aggs: Vec<Agg>,
    accs: Vec<Box<dyn Accumulator>>,
    /// Whether an accumulator reads its group's rows, so that each call of
    /// [`Grouping::add`] holds every row of its groups.
    whole: bool,
    index: Charged<GroupKeys, Option<RetainedCharge>>,
    groups: usize,
    /// The groups of the pass that were output.
    at: usize,
    memory: GroupMemory,
    /// Evaluated arguments of subtotals that have reached the pass's memory limit.
    deferred: Option<Box<Deferred>>,
    /// Whether the operator checks the output size of an eager grouping as it grows.
    eager: EagerCheck,
    /// Where rows of groups that do not fit go, when the query may spill.
    query: Option<Arc<QuerySpill>>,
    /// The state's bytes at which a pass takes no new groups, half the room the query
    /// had when the grouping or, for a later pass, the pass started.
    threshold: u64,
    /// Whether this pass takes no new groups.
    frozen: bool,
    /// The rows this pass passes on, by partition.
    writers: Vec<Option<SpillWriter>>,
    writer_charge: Option<RetainedCharge>,
    /// The partitions later passes read, each with how many times its rows were
    /// partitioned, which seeds the hash of its own partitions.
    pending: Charged<Vec<(Arc<SpillRun>, u64)>, Option<RetainedCharge>>,
    /// How many times the rows of this pass were partitioned.
    depth: u64,
    /// The bytes written to spill files, and the passes after the first.
    pub(crate) spilled: u64,
    pub(crate) passes: usize,
}

pub struct GroupMemory {
    charge: Option<RetainedCharge>,
    bytes: u64,
    reserved: u64,
    base: u64,
}

impl GroupMemory {
    fn spare(&self) -> u64 {
        self.reserved.saturating_sub(self.bytes)
    }

    /// Release speculative headroom above the current retained estimate so another
    /// charge on the query ledger can use that room.
    fn trim(&mut self) -> Result<()> {
        if self.reserved > self.bytes {
            if let Some(charge) = &mut self.charge {
                charge.resize(self.bytes)?;
            }
            self.reserved = self.bytes;
        }
        Ok(())
    }

    /// Admit `bytes` of transient scratch on `ctx`, reusing speculative headroom held
    /// above `self.bytes` if the query ledger is too full to admit `bytes` directly.
    pub(super) fn charge_scratch<'a>(&mut self, ctx: &'a Ctx, bytes: u64) -> Result<Charge<'a>> {
        match ctx.charge(bytes) {
            Ok(charge) => Ok(charge),
            Err(error) if memory_refused(&error) && self.spare() > 0 => {
                let taken = self.spare().min(bytes);
                let Some(charge) = &mut self.charge else {
                    return Err(error);
                };
                let scratch = charge.split(ctx, taken, bytes)?;
                self.reserved -= taken;
                Ok(scratch)
            }
            Err(error) => Err(error),
        }
    }

    /// Count `bytes` more of retained state. The charge grows ahead in steps of at
    /// least 64 KiB, still before the state does, so that adding many small groups does
    /// not update the memory ledger for each of them. It overstates the state by less
    /// than one step.
    fn retain(&mut self, bytes: u64) -> Result<()> {
        let retained = self.bytes.saturating_add(bytes);
        if retained > self.reserved {
            let reserved = retained.saturating_add((retained / 8).max(RETAIN_STEP));
            if let Some(charge) = &mut self.charge {
                if charge.resize(reserved).is_err() {
                    // Near the budget, reserve only what the state needs.
                    charge.resize(retained)?;
                    self.reserved = retained;
                } else {
                    self.reserved = reserved;
                }
            } else {
                self.reserved = reserved;
            }
        }
        self.bytes = retained;
        Ok(())
    }

    fn reset(&mut self) -> Result<()> {
        self.bytes = self.base;
        self.reserved = self.base;
        if let Some(charge) = &mut self.charge {
            charge.resize(self.base)?;
        }
        Ok(())
    }
}

/// Access to the pass's memory and deferred arguments during a batch fold.
pub enum BatchBudget<'a> {
    Retain(&'a mut dyn FnMut(u64) -> Result<()>),
    Memory(&'a mut GroupMemory),
    SpillSum(SumBudget<'a>),
}

impl<'a> BatchBudget<'a> {
    pub(super) fn retain(&mut self, bytes: u64) -> Result<()> {
        match self {
            Self::Retain(f) => f(bytes),
            Self::Memory(memory) => memory.retain(bytes),
            Self::SpillSum(b) => b.memory.retain(bytes),
        }
    }

    pub(super) fn charge_scratch<'c>(&mut self, ctx: &'c Ctx, bytes: u64) -> Result<Charge<'c>> {
        match self {
            Self::Retain(_) => ctx.charge(bytes),
            Self::Memory(memory) => memory.charge_scratch(ctx, bytes),
            Self::SpillSum(b) => b.memory.charge_scratch(ctx, bytes),
        }
    }

    pub(super) fn sum_budget(&mut self) -> Option<&mut SumBudget<'a>> {
        match self {
            Self::Retain(_) => None,
            Self::Memory(_) => None,
            Self::SpillSum(b) => Some(b),
        }
    }
}

/// Access to the pass's memory and deferred arguments during a spilling sum fold.
pub struct SumBudget<'a> {
    memory: &'a mut GroupMemory,
    threshold: u64,
    deferred: &'a mut Option<Box<Deferred>>,
    aggregate: usize,
}

impl SumBudget<'_> {
    pub(super) fn replace(&mut self, old: u64, new: u64) -> Result<bool> {
        if let Some(growth) = new.checked_sub(old) {
            if self.memory.bytes.saturating_add(growth) > self.threshold {
                return Ok(false);
            }
            match self.memory.retain(growth) {
                Ok(()) => Ok(true),
                Err(error) if memory_refused(&error) => Ok(false),
                Err(error) => Err(error),
            }
        } else {
            self.memory.bytes -= old - new;
            Ok(true)
        }
    }

    pub(super) fn defer(&mut self, ctx: &Ctx, slot: u32, id: Option<Id>) -> Result<()> {
        if self.deferred.is_none() {
            let stream = match Deferred::new(ctx) {
                Ok(stream) => stream,
                Err(error) if memory_refused(&error) && self.memory.spare() > 0 => {
                    self.memory.trim()?;
                    Deferred::new(ctx)?
                }
                Err(error) => return Err(error),
            };
            *self.deferred = Some(Box::new(stream));
        }
        self.deferred
            .as_mut()
            .expect("open deferred argument stream")
            .push(
                subtotal(slot as usize, self.aggregate),
                id.unwrap_or(Id::UNDEF),
            )
    }
}

impl ScratchAdmit for SumBudget<'_> {
    fn charge_scratch<'a>(&mut self, ctx: &'a Ctx, bytes: u64) -> Result<Charge<'a>> {
        self.memory.charge_scratch(ctx, bytes)
    }
}

impl SumAdmit for SumBudget<'_> {
    fn admit(&mut self, old: u64, new: u64) -> Result<bool> {
        self.replace(old, new)
    }
}

fn memory_refused(error: &Error) -> bool {
    matches!(error, Error::BudgetExceeded(b) if matches!(
        b.kind, crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
    ))
}

fn sum_or_avg(agg: &Agg) -> bool {
    matches!(agg.func, AggregateFunction::Sum | AggregateFunction::Avg)
}

pub(super) fn accumulator(
    ctx: &Ctx,
    agg: &Agg,
    charged: bool,
    spilling: bool,
) -> Box<dyn Accumulator> {
    if !running(ctx, agg) {
        return Box::new(Rows::new(agg));
    }
    if charged
        && agg.distinct
        && matches!(agg.func, AggregateFunction::Count)
        && ctx.spill.is_some()
        && ctx.shared().is_some()
    {
        return Box::new(super::acc::SpillCount::default());
    }
    let inner: Box<dyn Accumulator> = match agg.func {
        AggregateFunction::GroupConcat { .. } => Box::new(Concat::new(agg)),
        _ if spilling && sum_or_avg(agg) => Box::new(Running::new_generic(agg, false)),
        _ => Box::new(Running::new(agg, charged)),
    };
    if agg.distinct {
        Box::new(Distinct::new(inner, agg.expr.is_none()))
    } else {
        inner
    }
}

pub(super) fn accumulators(
    ctx: &Ctx,
    aggs: &[Agg],
    charged: bool,
    spilling: bool,
) -> Vec<Box<dyn Accumulator>> {
    aggs.iter()
        .map(|agg| accumulator(ctx, agg, charged, spilling))
        .collect()
}

pub(super) fn sources_of(agg_list: &[Agg], input: &[VarId]) -> Vec<Source> {
    agg_list
        .iter()
        .map(|agg| match &agg.expr {
            None => Source::Star,
            Some(_) if agg.fold.is_some() || agg.registered.is_some() => Source::Rows,
            Some(Expr::Var(v)) => Source::Column(input.iter().position(|x| x == v)),
            Some(expr) => Source::Expr(expr.clone()),
        })
        .collect()
}

pub(super) fn group_bytes_per_entry(key_count: usize, accs: &[Box<dyn Accumulator>]) -> u64 {
    let nk = key_count as u64;
    // The index entry, twice while the index grows, a boxed key for several key
    // columns, the key in `order`, and each accumulator's state for the group.
    // Text and values that states own are charged as they grow.
    let entry = if nk == 1 { 13 } else { 8 * nk + 16 + 21 };
    entry * 2 + nk * 8 + accs.iter().map(|a| a.group_bytes()).sum::<u64>() + 16
}

impl Grouping {
    /// A grouping on `keys` with `aggs` over rows of the variables `input`. `charged`
    /// counts its state against the query's memory, and `spill` lets a grouping whose
    /// aggregates keep running state pass rows to disk when its groups do not fit.
    pub(crate) fn new(
        ctx: &Ctx,
        keys: &[VarId],
        aggs: &[(VarId, Agg)],
        input: &[VarId],
        charged: bool,
        spill: bool,
    ) -> Result<Self> {
        let whole = !hashable(ctx, aggs);
        let query = if spill && !whole && !keys.is_empty() {
            ctx.spill.clone()
        } else {
            None
        };
        let agg_list: Vec<Agg> = aggs.iter().map(|(_, a)| a.clone()).collect();
        let bytes = if spill {
            aggs.len() as u64 * 256 + keys.len() as u64 * 64 + 1024
        } else {
            aggs.len() as u64 * 64 + keys.len() as u64 * 64 + 64
        };
        let charge = if charged {
            ctx.retained_charge(bytes)?
        } else {
            None
        };
        let accs = accumulators(ctx, &agg_list, charge.is_some(), query.is_some());
        let sources = sources_of(&agg_list, input);
        let index = Charged::rows(
            keys.len().max(1),
            if charged {
                ctx.retained_charge(0)?
            } else {
                None
            },
        )?;
        let mut grouping = Self {
            keys: keys
                .iter()
                .map(|k| input.iter().position(|v| v == k))
                .collect(),
            sources,
            aggs: agg_list,
            accs,
            whole,
            index,
            groups: 0,
            at: 0,
            memory: GroupMemory {
                charge,
                bytes,
                reserved: bytes,
                base: bytes,
            },
            deferred: None,
            eager: EagerCheck::Off,
            query,
            threshold: 0,
            frozen: false,
            writers: Vec::new(),
            writer_charge: None,
            pending: Charged::empty(ctx.retained_charge(0)?)?,
            depth: 0,
            spilled: 0,
            passes: 0,
        };
        if keys.is_empty() {
            grouping.insert(ctx, &[])?;
        }
        Ok(grouping)
    }

    /// Whether every aggregate counts rows, so that a count of the input answers them.
    pub(crate) fn only_counts_rows(&self) -> bool {
        self.keys.is_empty()
            && !self.whole
            && self
                .aggs
                .iter()
                .all(|agg| agg.expr.is_none() && !agg.distinct)
    }

    /// Count `rows` more rows in every aggregate of an ungrouped grouping of which
    /// [`Grouping::only_counts_rows`] holds.
    pub(crate) fn count_rows(&mut self, rows: u64) -> Result<()> {
        for acc in &mut self.accs {
            acc.as_any()
                .downcast_mut::<Running>()
                .expect("a running count")
                .add_rows(rows)?;
        }
        Ok(())
    }

    /// Add a group with these keys and return its number.
    fn insert(&mut self, ctx: &Ctx, key: &[Id]) -> Result<u32> {
        let at = crate::sparql::table::row_slot(self.groups)?;
        let next = self.groups.saturating_add(1);
        match self.eager {
            EagerCheck::Off => ctx.check_rows(next)?,
            EagerCheck::RowsOnly | EagerCheck::Full => ctx.check_output_rows(next)?,
        }
        // Admit the accumulator vectors' growth and the largest old
        // allocation that can coexist with it. The key table and its arena
        // grow together and retain their own exact allocation.
        let mut growth = 0u64;
        let mut overlap = 0u64;
        for acc in &self.accs {
            growth = growth.saturating_add(acc.init_growth(1));
            overlap = overlap.max(acc.init_overlap(1));
        }
        let _overlap = if overlap > 0 && self.memory.charge.is_some() {
            Some(self.memory.charge_scratch(ctx, overlap)?)
        } else {
            None
        };
        if !key.is_empty() {
            self.index.reserve(1, || ctx.check())?;
        }
        if growth > 0 {
            self.memory.retain(growth)?;
        }
        if !key.is_empty() {
            let inserted = self.index.insert_reserved(key, GroupKeys::hash(key));
            debug_assert!(inserted);
        }
        for acc in &mut self.accs {
            acc.init(1);
        }
        self.groups += 1;
        Ok(at)
    }

    /// Add a group with these keys, or pass its rows on when the pass is full.
    fn place(&mut self, ctx: &Ctx, key: &[Id]) -> Result<u32> {
        // A pass also stops taking groups when what else the query holds leaves less
        // than a quarter of the room it had, so that the batches in flight still fit.
        if self.query.is_some()
            && self.groups > 0
            && (self.memory.bytes.saturating_add(self.index.bytes()) >= self.threshold
                || ctx.memory_room() < self.threshold / 2)
        {
            self.frozen = true;
        }
        if self.frozen {
            return Ok(PASSED);
        }
        match self.insert(ctx, key) {
            Ok(group) => Ok(group),
            // A pass that holds a group passes on the groups that do not fit.
            Err(error) if self.query.is_some() && self.groups > 0 && memory_refused(&error) => {
                // A refusal the query recorded elsewhere, which the check of the keys'
                // growth returned, ends the query and does not freeze the pass.
                ctx.check()?;
                self.frozen = true;
                Ok(PASSED)
            }
            Err(error) => Err(error),
        }
    }

    /// Size a pass from the room the query has when it starts, once the input it read
    /// and the pass before it have given their memory back.
    pub(crate) fn start_pass(&mut self, ctx: &Ctx) {
        if self.query.is_some() {
            self.threshold = (ctx.memory_room() / 2).max(MIN_PASS_BYTES);
        }
    }

    /// The slot of every row of `table`, adding groups as they appear.
    fn slots(&mut self, ctx: &Ctx, table: &Table) -> Result<Vec<u32>> {
        let mut slots: Vec<u32> = Vec::with_capacity(table.len);
        let width = self.keys.len() + self.aggs.len();
        if self.keys.is_empty() {
            slots.resize(table.len, 0);
        } else if let [Some(column)] = self.keys.as_slice() {
            let column = &table.cols[*column];
            let mut base = 0;
            while base < column.len() {
                ctx.check()?;
                if self.eager == EagerCheck::Full && base.is_multiple_of(65_536) {
                    ctx.check_output(self.groups, width)?;
                }
                let end = column.len().min(base + 1024);
                for &id in &column[base..end] {
                    let found = self.index.single_slot(id);
                    slots.push(match found {
                        Some(group) => group,
                        None => self.place(ctx, &[id])?,
                    });
                }
                base = end;
            }
        } else {
            let mut key = vec![Id::UNDEF; self.keys.len()];
            for row in 0..table.len {
                if row.is_multiple_of(1024) {
                    ctx.check()?;
                    if self.eager == EagerCheck::Full && row.is_multiple_of(65_536) {
                        ctx.check_output(self.groups, width)?;
                    }
                }
                for (k, column) in key.iter_mut().zip(&self.keys) {
                    *k = column.map_or(Id::UNDEF, |c| table.cols[c][row]);
                }
                let found = self.index.slot(&key, GroupKeys::hash(&key));
                slots.push(match found {
                    Some(group) => group,
                    None => self.place(ctx, &key)?,
                });
            }
        }
        Ok(slots)
    }

    /// Fold the rows of `table`, whose variables are the grouping's input, into their
    /// groups. A grouping over whole groups takes one call that holds every row of each
    /// of its groups.
    pub(crate) fn add(&mut self, ctx: &Ctx, table: &Table, report: &mut ExprReport) -> Result<()> {
        if self.whole {
            crate::sparql::table::row_end(table.len)?;
        }
        // The group of every row of the batch, then each aggregate over the whole
        // batch, so that the kind of an aggregate is matched once per batch.
        let _slots = ctx.charge(table.len as u64 * 4 + 64)?;
        let mut slots = self.slots(ctx, table)?;
        // Rows of groups this pass does not hold go to the next pass.
        let passed = if self.frozen {
            slots.iter().filter(|&&slot| slot == PASSED).count()
        } else {
            0
        };
        let kept;
        let table = if passed > 0 {
            self.pass_on(ctx, table, &slots, passed)?;
            let charge =
                ctx.charge((table.len - passed) as u64 * table.cols.len() as u64 * 8 + 256)?;
            let mut rows = Table::new(table.vars.clone());
            for (to, from) in rows.cols.iter_mut().zip(&table.cols) {
                to.reserve_exact(table.len - passed);
                to.extend(
                    from.iter()
                        .zip(&slots)
                        .filter(|&(_, &slot)| slot != PASSED)
                        .map(|(&id, _)| id),
                );
            }
            rows.len = table.len - passed;
            slots.retain(|&slot| slot != PASSED);
            kept = (rows, charge);
            &kept.0
        } else {
            table
        };
        // Expression arguments are evaluated once per batch into charged columns.
        let expr_count = self
            .sources
            .iter()
            .filter(|source| matches!(source, Source::Expr(_)))
            .count();
        let _scratch = if expr_count > 0 {
            Some(ctx.charge(expr_count as u64 * (table.len as u64 * 8 + 64))?)
        } else {
            None
        };
        let computed = if expr_count > 0 {
            self.sources
                .iter()
                .map(|source| match source {
                    Source::Expr(expr) => compute_column(ctx, table, expr, report).map(Some),
                    _ => Ok(None),
                })
                .collect::<Result<Vec<Option<Vec<Id>>>>>()?
        } else {
            Vec::new()
        };
        self.fold_computed(ctx, table, &slots, &computed)
    }

    /// Fold `table` using already-evaluated expression columns (used by sequential
    /// fallback from parallel grouping so expressions and `ExprReport` are never run twice).
    fn add_with_computed(
        &mut self,
        ctx: &Ctx,
        table: &Table,
        computed: &[Option<Vec<Id>>],
    ) -> Result<()> {
        debug_assert!(!self.frozen && self.query.is_none());
        let _slots = ctx.charge(table.len as u64 * 4 + 64)?;
        let slots = self.slots(ctx, table)?;
        self.fold_computed(ctx, table, &slots, computed)
    }

    fn fold_computed(
        &mut self,
        ctx: &Ctx,
        table: &Table,
        slots: &[u32],
        computed: &[Option<Vec<Id>>],
    ) -> Result<()> {
        // The rows of each group, for the aggregates that read them.
        let index = self
            .whole
            .then(|| -> Result<RowIndex> {
                let _index = ctx.charge(table.len as u64 * 4 + self.groups as u64 * 8 + 64)?;
                Ok(RowIndex::new(slots, self.groups))
            })
            .transpose()?;
        for a in 0..self.sources.len() {
            ctx.check()?;
            let values = computed.get(a).and_then(Option::as_deref);
            let arg = match (&self.sources[a], values) {
                (_, Some(values)) => Arg::Column(values),
                (Source::Star | Source::Rows, _) => Arg::Star,
                (Source::Column(Some(c)), _) => Arg::Column(&table.cols[*c]),
                (Source::Column(None), _) => Arg::Unbound,
                (Source::Expr(_), None) => unreachable!("a computed argument"),
            };
            // Rows of groups that keep running state go in chunks, so that what their
            // state grows by is charged as it grows.
            let chunk = if self.whole {
                slots.len().max(1)
            } else {
                CHUNK_ROWS
            };
            let mut base = 0;
            loop {
                let end = slots.len().min(base + chunk);
                let batch = Batch {
                    table,
                    arg: match arg {
                        Arg::Column(values) => Arg::Column(&values[base..end]),
                        other => other,
                    },
                    rows: index.as_ref(),
                    weights: None,
                    base,
                };
                if self.query.is_some() {
                    let mut budget = BatchBudget::SpillSum(SumBudget {
                        memory: &mut self.memory,
                        threshold: self.threshold,
                        deferred: &mut self.deferred,
                        aggregate: a,
                    });
                    self.accs[a].add_batch(ctx, &batch, &slots[base..end], &mut budget)?;
                } else {
                    let mut budget = BatchBudget::Memory(&mut self.memory);
                    self.accs[a].add_batch(ctx, &batch, &slots[base..end], &mut budget)?;
                }
                ctx.check()?;
                base = end;
                if base >= slots.len() {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Write the rows of `table` whose slot is [`PASSED`] to the partitions of later
    /// passes.
    fn pass_on(&mut self, ctx: &Ctx, table: &Table, slots: &[u32], rows: usize) -> Result<()> {
        let query = self.query.clone().expect("a spilling grouping");
        let _gather = ctx.charge(
            rows as u64 * table.cols.len() as u64 * 8
                + (PARTITIONS * size_of::<Vec<usize>>()) as u64,
        )?;
        let mut parts: Vec<Charged<Vec<usize>, _>> = (0..PARTITIONS)
            .map(|_| Charged::empty(ctx.charge(0)?))
            .collect::<Result<_>>()?;
        for (row, _) in slots
            .iter()
            .enumerate()
            .filter(|&(_, &slot)| slot == PASSED)
        {
            let hash = crate::sparql::cursor::row_hash(
                self.depth,
                self.keys
                    .iter()
                    .map(|key| key.map_or(Id::UNDEF, |c| table.cols[c][row])),
            );
            parts[(hash >> 60) as usize % PARTITIONS].push(row)?;
        }
        if self.writers.is_empty() {
            self.writer_charge =
                ctx.retained_charge((PARTITIONS * size_of::<Option<SpillWriter>>()) as u64)?;
            self.writers.resize_with(PARTITIONS, || None);
        }
        for (part, rows) in parts.iter().enumerate() {
            if rows.is_empty() {
                continue;
            }
            let columns: Vec<Vec<Id>> = table
                .cols
                .iter()
                .map(|column| rows.iter().map(|&row| column[row]).collect())
                .collect();
            let writer = &mut self.writers[part];
            if writer.is_none() {
                *writer =
                    Some(query.create_charged(ctx, SpillKind::GroupPartition, table.cols.len())?);
            }
            let slices: Vec<&[Id]> = columns.iter().map(Vec::as_slice).collect();
            let writer = writer.as_mut().expect("an open spill file");
            let mut frame_rows = rows.len().min(crate::spill::FRAME_ROWS);
            let _frame = loop {
                match ctx.charge(query.frame_writer_bytes(slices.len(), frame_rows)) {
                    Err(e) if frame_rows > 1 && crate::sparql::ctx::is_memory_refusal(&e) => {
                        frame_rows /= 2;
                    }
                    result => break result?,
                }
            };
            writer.set_frame_rows(frame_rows);
            writer.write(&slices, rows.len())?;
            writer.release_buffers();
        }
        Ok(())
    }

    /// Close the partitions this pass passed rows to, once its input has ended.
    pub(crate) fn end_input(&mut self) -> Result<()> {
        for writer in std::mem::take(&mut self.writers).into_iter().flatten() {
            let run = writer.finish()?;
            self.spilled = self.spilled.saturating_add(run.bytes());
            self.pending.push((Arc::new(run), self.depth + 1))?;
        }
        self.writer_charge = None;
        if let Some(deferred) = &mut self.deferred {
            deferred.seal()?;
            self.spilled += deferred.take_written();
        }
        self.memory.trim()?;
        Ok(())
    }

    /// The exact number of rows for which the next output reserves columns.
    pub(crate) fn output_rows(&self, cap: usize) -> usize {
        cap.min(self.groups - self.at)
    }

    /// Up to `cap` groups of the pass not yet output, as rows of the keys and then the
    /// aggregates' values, or `None` once the pass is output.
    pub(crate) fn output(
        &mut self,
        ctx: &Ctx,
        vars: &[VarId],
        cap: usize,
    ) -> Result<Option<Table>> {
        let mut scratch = crate::sparql::exec::DirectScratch;
        self.output_with_scratch(ctx, vars, cap, &mut scratch)
    }

    pub(crate) fn output_with_scratch(
        &mut self,
        ctx: &Ctx,
        vars: &[VarId],
        cap: usize,
        scratch: &mut dyn ScratchAdmit,
    ) -> Result<Option<Table>> {
        self.output_except(ctx, vars, cap, scratch, &[])
    }

    /// In a single in-memory pass the slot of an output row is its input
    /// ordinal to top-k. Only that consumer may request unfinished columns.
    pub(crate) fn output_except(
        &mut self,
        ctx: &Ctx,
        vars: &[VarId],
        cap: usize,
        scratch: &mut dyn ScratchAdmit,
        unfinished: &[(usize, usize)],
    ) -> Result<Option<Table>> {
        debug_assert!(unfinished.is_empty() || self.query.is_none());
        // Release speculative group-growth headroom before finalizing results,
        // reading deferred spill frames, or interning output terms.
        self.memory.trim()?;
        let n = self.output_rows(cap);
        if n == 0 {
            return Ok(None);
        }
        let nk = self.keys.len();
        let mut out = Table::new(vars.to_vec());
        for col in &mut out.cols {
            col.reserve_exact(n);
        }
        for k in 0..nk {
            for (i, g) in (self.at..self.at + n).enumerate() {
                if i.is_multiple_of(4_096) {
                    ctx.check()?;
                }
                out.cols[k].push(self.index.cell(g, k));
            }
        }
        if let Some(deferred) = &mut self.deferred {
            // Replay the shared spill stream in its slot and aggregate order.
            for g in self.at..self.at + n {
                ctx.check()?;
                for (a, acc) in self.accs.iter_mut().enumerate() {
                    let release = acc.finish_release(g);
                    let id = acc.finish_replay(ctx, g, a, deferred, scratch)?;
                    if release != 0 {
                        self.memory.bytes = self.memory.bytes.saturating_sub(release);
                        self.memory.trim()?;
                    }
                    ctx.check()?;
                    out.cols[nk + a].push(id);
                }
            }
            self.spilled += deferred.take_written();
            if deferred.is_empty() {
                self.deferred = None;
            }
        } else {
            for (a, acc) in self.accs.iter_mut().enumerate() {
                ctx.check()?;
                if unfinished.iter().any(|&(_, agg)| agg == a) {
                    out.cols[nk + a].resize(n, Id::UNDEF);
                    continue;
                }
                for (i, g) in (self.at..self.at + n).enumerate() {
                    if i.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    let release = acc.finish_release(g);
                    let id = acc.finish_with(ctx, g, scratch)?;
                    if release != 0 {
                        self.memory.bytes = self.memory.bytes.saturating_sub(release);
                        self.memory.trim()?;
                    }
                    ctx.check()?;
                    out.cols[nk + a].push(id);
                }
            }
        }
        for acc in &mut self.accs {
            let (written, passes) = acc.take_spill();
            self.spilled = self.spilled.saturating_add(written);
            self.passes = self.passes.saturating_add(passes);
        }
        ctx.check()?;
        self.memory.trim()?;
        out.len = n;
        self.at += n;
        Ok(Some(out))
    }

    /// Finish one retained SUM or AVG. The input ordinal names a slot
    /// even for ties and screened rows, since the heap counts both.
    pub(crate) fn finish_kept(&mut self, ctx: &Ctx, slot: usize, agg: usize) -> Result<Id> {
        ctx.check()?;
        debug_assert!(self.query.is_none() && slot < self.groups);
        let acc = &mut self.accs[agg];
        let release = acc.finish_release(slot);
        let id = acc.finish_with(ctx, slot, &mut crate::sparql::exec::DirectScratch)?;
        if release != 0 {
            self.memory.bytes = self.memory.bytes.saturating_sub(release);
            self.memory.trim()?;
        }
        Ok(id)
    }

    /// Free the output pass and start the next one over the rows it passed on, which
    /// the returned reader gives. `None` when no rows were passed on.
    pub(crate) fn next_pass(&mut self, ctx: &Ctx) -> Result<Option<SpillReader>> {
        let Some((run, depth)) = self.pending.pop() else {
            return Ok(None);
        };
        self.index = Charged::rows(
            self.keys.len().max(1),
            if self.memory.charge.is_some() {
                ctx.retained_charge(0)?
            } else {
                None
            },
        )?;
        self.accs = accumulators(ctx, &self.aggs, self.memory.charge.is_some(), true);
        self.groups = 0;
        self.at = 0;
        self.frozen = false;
        self.memory.reset()?;
        self.depth = depth;
        self.passes += 1;
        Ok(Some(run.reader()?))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn whole_sequential_with_computed(
    ctx: &Ctx,
    table: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    charged: bool,
    eager: bool,
    vars: &[VarId],
    computed: Vec<Option<Vec<Id>>>,
    expr_scratch: Option<Charge<'_>>,
) -> Result<Table> {
    let mut grouping = Grouping::new(ctx, keys, aggs, &table.vars, charged, false)?;
    // While `expr_scratch` is still held, enforce row limits (including
    // `max_rows_produced`) as groups are inserted and defer the memory half of
    // `check_output` until after expression scratch and slots drop.
    grouping.eager = if eager {
        EagerCheck::RowsOnly
    } else {
        EagerCheck::Off
    };
    if eager {
        ctx.check_output_rows(grouping.groups)?;
    }
    if grouping.only_counts_rows() {
        grouping.count_rows(table.len as u64)?;
    } else {
        grouping.add_with_computed(ctx, table, &computed)?;
    }
    drop(computed);
    drop(expr_scratch);
    if eager {
        ctx.check_output(grouping.groups, vars.len())?;
    }
    Ok(grouping
        .output(ctx, vars, usize::MAX)?
        .unwrap_or_else(|| Table::new(vars.to_vec())))
}

fn whole_inner(
    ctx: &Ctx,
    table: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    charged: bool,
    eager: bool,
    report: &mut ExprReport,
) -> Result<(Table, bool)> {
    let only_counts = keys.is_empty()
        && hashable(ctx, aggs)
        && aggs.iter().all(|(_, a)| a.expr.is_none() && !a.distinct);
    if only_counts {
        ctx.check()?;
        if eager {
            ctx.check_output(1, aggs.len())?;
        } else {
            ctx.check_rows(1)?;
        }
        let vars: Vec<VarId> = aggs.iter().map(|(v, _)| *v).collect();
        let mut out = Table::new(vars);
        if !aggs.is_empty() {
            let count = crate::sparql::exec::count_id(ctx, table.len as u64)?;
            for col in &mut out.cols {
                col.reserve_exact(1);
                col.push(count);
            }
        }
        out.len = 1;
        return Ok((out, false));
    }
    let has_observable_agg_expr = aggs.iter().any(|(_, a)| observable_argument(ctx, a));
    if !keys.is_empty()
        && table.sorted.starts_with(keys)
        && hashable(ctx, aggs)
        && !has_observable_agg_expr
    {
        return whole_sorted_runs(ctx, table, keys, aggs, charged, eager, report)
            .map(|out| (out, false));
    }
    if eager
        && !only_counts
        && !has_observable_agg_expr
        && table.len >= super::par::PAR_GROUP_THRESHOLD
        && table.len <= u32::MAX as usize
        && rayon::current_num_threads() > 1
        && hashable(ctx, aggs)
    {
        return super::par::whole_parallel_observing_merge_fallback(
            ctx, table, keys, aggs, charged, eager, report,
        );
    }
    let mut vars = keys.to_vec();
    vars.extend(aggs.iter().map(|(v, _)| *v));
    let mut grouping = Grouping::new(ctx, keys, aggs, &table.vars, charged, false)?;
    grouping.eager = if eager {
        EagerCheck::Full
    } else {
        EagerCheck::Off
    };
    if eager {
        ctx.check_output_rows(grouping.groups)?;
    }
    if grouping.only_counts_rows() {
        grouping.count_rows(table.len as u64)?;
    } else {
        grouping.add(ctx, table, report)?;
    }
    Ok((
        grouping
            .output(ctx, &vars, usize::MAX)?
            .unwrap_or_else(|| Table::new(vars)),
        false,
    ))
}

/// GROUP BY over a table that holds the whole input, for the eager executor and for
/// the finished groups of an input ordered on the keys. Returns the keys and then the
/// aggregates' values, one row per group in order of first appearance, and one row for
/// an ungrouped aggregate over no rows. `eager` checks the output's size against the
/// query's limits as the groups grow, as an eager table is checked.
pub(crate) fn whole(
    ctx: &Ctx,
    table: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    charged: bool,
    eager: bool,
    report: &mut ExprReport,
) -> Result<Table> {
    whole_inner(ctx, table, keys, aggs, charged, eager, report).map(|(out, _)| out)
}

#[cfg(test)]
pub(crate) fn whole_observing_range_merge_fallback(
    ctx: &Ctx,
    table: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    charged: bool,
    eager: bool,
    report: &mut ExprReport,
) -> Result<(Table, bool)> {
    whole_inner(ctx, table, keys, aggs, charged, eager, report)
}

/// Chunk size for feeding a single sorted run to a general running accumulator.
const SORTED_ZERO_CHUNK: usize = 4_096;
static SORTED_ZERO_SLOTS: [u32; SORTED_ZERO_CHUNK] = [0; SORTED_ZERO_CHUNK];

#[inline]
fn same_sorted_key(table: &Table, key_cols: &[Option<usize>], a: usize, b: usize) -> bool {
    match key_cols {
        [Some(c)] => table.cols[*c][a] == table.cols[*c][b],
        [Some(c0), Some(c1)] => {
            table.cols[*c0][a] == table.cols[*c0][b] && table.cols[*c1][a] == table.cols[*c1][b]
        }
        _ => key_cols.iter().all(|c| match c {
            Some(col) => table.cols[*col][a] == table.cols[*col][b],
            None => true,
        }),
    }
}

enum SortedAgg {
    CountStar,
    CountCol,
    SumAvg { is_avg: bool, agg: Agg },
    General(Box<dyn Accumulator>),
}

impl SortedAgg {
    fn new(ctx: &Ctx, agg: &Agg, charged: bool) -> Self {
        if !agg.distinct {
            match agg.func {
                AggregateFunction::Count if agg.expr.is_none() => return Self::CountStar,
                AggregateFunction::Count => return Self::CountCol,
                AggregateFunction::Sum => {
                    return Self::SumAvg {
                        is_avg: false,
                        agg: agg.clone(),
                    };
                }
                AggregateFunction::Avg => {
                    return Self::SumAvg {
                        is_avg: true,
                        agg: agg.clone(),
                    };
                }
                _ => {}
            }
        }
        Self::General(accumulator(ctx, agg, charged, false))
    }
}

struct RunPayloadAdmit<'a> {
    memory: &'a mut GroupMemory,
    held: u64,
}

impl ScratchAdmit for RunPayloadAdmit<'_> {
    fn charge_scratch<'c>(&mut self, ctx: &'c Ctx, bytes: u64) -> Result<Charge<'c>> {
        self.memory.charge_scratch(ctx, bytes)
    }
}

impl SumAdmit for RunPayloadAdmit<'_> {
    fn admit(&mut self, _old: u64, new_bytes: u64) -> Result<bool> {
        if new_bytes > self.held {
            self.memory.retain(new_bytes - self.held)?;
            self.held = new_bytes;
        }
        Ok(true)
    }
}

/// Distinguishes a cooperative peer-abort from a real worker error so a peer's
/// early exit never masks another worker's `Error::BudgetExceeded(Memory)`.
enum RunErr {
    PeerAborted,
    Real(Error),
}

impl From<Error> for RunErr {
    fn from(e: Error) -> Self {
        Self::Real(e)
    }
}

fn fold_sum_avg_run(
    ctx: &Ctx,
    is_avg: bool,
    agg: &Agg,
    slice: &[Id],
    run_memory: &mut GroupMemory,
    abort: Option<&AtomicBool>,
) -> std::result::Result<Id, RunErr> {
    debug_assert!(!slice.is_empty());
    match slice[0].tag() {
        Tag::Int => {
            let mut sum: i64 = 0;
            let mut fallback_at = None;
            for (i, &id) in slice.iter().enumerate() {
                if i.is_multiple_of(4_096) {
                    if abort.is_some_and(|a| a.load(Ordering::Relaxed)) {
                        return Err(RunErr::PeerAborted);
                    }
                    ctx.check()?;
                }
                if id.tag() == Tag::Int
                    && let Some(s) = sum.checked_add(id.as_i64())
                {
                    sum = s;
                    continue;
                }
                fallback_at = Some(i);
                break;
            }
            if let Some(idx) = fallback_at {
                let state = AggState::Sum {
                    acc: if idx == 0 {
                        SumAcc::Int {
                            sum: 0,
                            min: 0,
                            max: 0,
                        }
                    } else if idx == 1 {
                        SumAcc::Int {
                            sum,
                            min: sum.min(0),
                            max: sum.max(0),
                        }
                    } else {
                        SumAcc::IntRetracted(i128::from(sum))
                    },
                    rows: idx as u64,
                    errs: 0,
                    deferred: false,
                };
                return finish_sum_avg_slow_tail(ctx, agg, &slice[idx..], state, run_memory, abort);
            }
            let mut scratch = DirectScratch;
            Ok(finish_compact_int_sum_raw(
                ctx,
                is_avg,
                sum,
                slice.len() as u64,
                &mut scratch,
            )?)
        }
        Tag::Double => {
            let mut sum: f64 = 0.0;
            let mut fallback_at = None;
            for (i, &id) in slice.iter().enumerate() {
                if i.is_multiple_of(4_096) {
                    if abort.is_some_and(|a| a.load(Ordering::Relaxed)) {
                        return Err(RunErr::PeerAborted);
                    }
                    ctx.check()?;
                }
                match id.tag() {
                    Tag::Double => sum += id.as_f64(),
                    Tag::Int => sum += id.as_i64() as f64,
                    _ => {
                        fallback_at = Some(i);
                        break;
                    }
                }
            }
            if let Some(idx) = fallback_at {
                let state = AggState::Sum {
                    acc: SumAcc::Double(Double::from(sum)),
                    rows: idx as u64,
                    errs: 0,
                    deferred: false,
                };
                return finish_sum_avg_slow_tail(ctx, agg, &slice[idx..], state, run_memory, abort);
            }
            Ok(finish_compact_double_sum_raw(
                ctx,
                is_avg,
                sum,
                slice.len() as u64,
            )?)
        }
        _ => {
            let state = AggState::new(agg);
            finish_sum_avg_slow_tail(ctx, agg, slice, state, run_memory, abort)
        }
    }
}

fn finish_sum_avg_slow_tail(
    ctx: &Ctx,
    agg: &Agg,
    tail: &[Id],
    mut state: AggState,
    run_memory: &mut GroupMemory,
    abort: Option<&AtomicBool>,
) -> std::result::Result<Id, RunErr> {
    let mut admit = RunPayloadAdmit {
        memory: run_memory,
        held: 0,
    };
    for (i, &id) in tail.iter().enumerate() {
        if i.is_multiple_of(1_024) {
            if abort.is_some_and(|a| a.load(Ordering::Relaxed)) {
                return Err(RunErr::PeerAborted);
            }
            ctx.check()?;
        }
        let _ = state.add_admitted(ctx, agg, Some(id), &mut admit)?;
    }
    let id = state.finish_with(ctx, agg, &mut admit)?;
    run_memory.reset()?;
    ctx.check()?;
    Ok(id)
}

type SortedChunk = (Vec<Vec<Id>>, usize, GroupMemory);

#[allow(clippy::too_many_arguments)]
fn fold_sorted_range(
    ctx: &Ctx,
    table: &Table,
    range: Range<usize>,
    key_cols: &[Option<usize>],
    sources: &[Source],
    agg_list: &[Agg],
    computed: &[Option<Vec<Id>>],
    charged: bool,
    eager: bool,
    shared_groups: Option<&AtomicUsize>,
    abort: Option<&AtomicBool>,
) -> std::result::Result<SortedChunk, RunErr> {
    let nk = key_cols.len();
    let width = nk + agg_list.len();
    // Declare `out_memory` before `cols` so on early error return Rust drops `cols`
    // before releasing `out_memory`'s retained budget credit.
    let mut out_memory = GroupMemory {
        charge: if charged {
            ctx.retained_charge(0)?
        } else {
            None
        },
        bytes: 0,
        reserved: 0,
        base: 0,
    };
    let mut cols: Vec<Vec<Id>> = (0..width).map(|_| Vec::new()).collect();
    let mut run_memory = GroupMemory {
        charge: if charged {
            ctx.retained_charge(0)?
        } else {
            None
        },
        bytes: 0,
        reserved: 0,
        base: 0,
    };
    let mut sorted_aggs: Vec<SortedAgg> = agg_list
        .iter()
        .map(|agg| SortedAgg::new(ctx, agg, charged))
        .collect();
    let mut groups = 0usize;
    let mut unflushed = 0usize;
    let mut row = range.start;
    let end = range.end;
    let mut scratch = DirectScratch;

    while row < end {
        if groups.is_multiple_of(1_024) {
            if abort.is_some_and(|a| a.load(Ordering::Relaxed)) {
                return Err(RunErr::PeerAborted);
            }
            ctx.check()?;
        }
        let run_start = row;
        row += 1;
        let mut scan_steps = 0usize;
        while row < end && same_sorted_key(table, key_cols, run_start, row) {
            row += 1;
            scan_steps += 1;
            if scan_steps.is_multiple_of(4_096) {
                if abort.is_some_and(|a| a.load(Ordering::Relaxed)) {
                    return Err(RunErr::PeerAborted);
                }
                ctx.check()?;
            }
        }
        let run_end = row;
        let run_len = run_end - run_start;

        groups += 1;
        unflushed += 1;
        if let Some(shared) = shared_groups {
            if unflushed >= 64 {
                let total = shared.fetch_add(unflushed, Ordering::Relaxed) + unflushed;
                unflushed = 0;
                ctx.check_output_rows(total)?;
            }
        } else if eager {
            ctx.check_output_rows(groups)?;
        } else {
            ctx.check_rows(groups)?;
        }

        // Admit actual backing capacity growth and per-column reallocation overlap
        // before growing output columns.
        if width > 0 && cols[0].len() == cols[0].capacity() {
            let old_cap = cols[0].capacity();
            let next_cap =
                sparkles_budget::sizes::vec_grown(old_cap, cols[0].len(), 1, size_of::<Id>());
            let grow = next_cap.saturating_sub(old_cap);
            let cap_delta = (width as u64)
                .saturating_mul(grow as u64)
                .saturating_mul(size_of::<Id>() as u64);
            let overlap_bytes = (old_cap as u64).saturating_mul(size_of::<Id>() as u64);
            let _overlap = if charged && overlap_bytes > 0 {
                Some(out_memory.charge_scratch(ctx, overlap_bytes)?)
            } else {
                None
            };
            out_memory.retain(cap_delta)?;
            for col in &mut cols {
                col.reserve_exact(grow);
            }
            drop(_overlap);
        }

        for (k, col_idx) in key_cols.iter().enumerate() {
            let id = col_idx.map_or(Id::UNDEF, |c| table.cols[c][run_start]);
            cols[k].push(id);
        }

        for (a, agg_runner) in sorted_aggs.iter_mut().enumerate() {
            let id = match agg_runner {
                SortedAgg::CountStar => Id::from_i64(run_len as i64).unwrap_or(Id::UNDEF),
                SortedAgg::CountCol => {
                    let values = match (&sources[a], &computed[a]) {
                        (_, Some(vals)) => Some(vals.as_slice()),
                        (Source::Column(Some(c)), _) => Some(table.cols[*c].as_slice()),
                        (Source::Column(None), _) => None,
                        (Source::Star | Source::Rows, _) => None,
                        (Source::Expr(_), None) => unreachable!("a computed argument"),
                    };
                    if let Some(vals) = values {
                        let mut n = 0u64;
                        for (i, v) in vals[run_start..run_end].iter().enumerate() {
                            if i.is_multiple_of(4_096) {
                                if abort.is_some_and(|ab| ab.load(Ordering::Relaxed)) {
                                    return Err(RunErr::PeerAborted);
                                }
                                ctx.check()?;
                            }
                            n += u64::from(!v.is_undef());
                        }
                        Id::from_i64(n as i64).unwrap_or(Id::UNDEF)
                    } else {
                        Id::from_i64(0).expect("0 fits inline")
                    }
                }
                SortedAgg::SumAvg { is_avg, agg } => {
                    let values = match (&sources[a], &computed[a]) {
                        (_, Some(vals)) => Some(vals.as_slice()),
                        (Source::Column(Some(c)), _) => Some(table.cols[*c].as_slice()),
                        (Source::Column(None), _) => None,
                        (Source::Star | Source::Rows, _) => None,
                        (Source::Expr(_), None) => unreachable!("a computed argument"),
                    };
                    if let Some(vals) = values {
                        fold_sum_avg_run(
                            ctx,
                            *is_avg,
                            agg,
                            &vals[run_start..run_end],
                            &mut run_memory,
                            abort,
                        )?
                    } else if *is_avg && ctx.aggregate_errors.avg_of_errors_zero() {
                        Id::from_i64(0).expect("0 fits inline")
                    } else {
                        Id::UNDEF
                    }
                }
                SortedAgg::General(acc) => {
                    acc.clear();
                    acc.init(1);
                    let arg = match (&sources[a], &computed[a]) {
                        (_, Some(vals)) => Arg::Column(vals.as_slice()),
                        (Source::Star | Source::Rows, _) => Arg::Star,
                        (Source::Column(Some(c)), _) => Arg::Column(table.cols[*c].as_slice()),
                        (Source::Column(None), _) => Arg::Unbound,
                        (Source::Expr(_), None) => unreachable!("a computed argument"),
                    };
                    let mut pos = run_start;
                    while pos < run_end {
                        if abort.is_some_and(|ab| ab.load(Ordering::Relaxed)) {
                            return Err(RunErr::PeerAborted);
                        }
                        let chunk_end = run_end.min(pos + SORTED_ZERO_CHUNK);
                        let chunk_len = chunk_end - pos;
                        let batch = Batch {
                            table,
                            arg: match arg {
                                Arg::Column(vals) => Arg::Column(&vals[pos..chunk_end]),
                                other => other,
                            },
                            rows: None,
                            weights: None,
                            base: pos,
                        };
                        let mut budget = BatchBudget::Memory(&mut run_memory);
                        acc.add_batch(ctx, &batch, &SORTED_ZERO_SLOTS[..chunk_len], &mut budget)?;
                        ctx.check()?;
                        pos = chunk_end;
                    }
                    let res = acc.finish_with(ctx, 0, &mut scratch)?;
                    acc.clear();
                    run_memory.reset()?;
                    res
                }
            };
            cols[nk + a].push(id);
        }
    }

    if let Some(shared) = shared_groups
        && unflushed > 0
    {
        let total = shared.fetch_add(unflushed, Ordering::Relaxed) + unflushed;
        ctx.check_output_rows(total)?;
    }
    out_memory.trim()?;
    run_memory.reset()?;
    Ok((cols, groups, out_memory))
}

/// Eager sorted-run GROUP BY fast path for inputs already ordered on `keys` in raw `Id`
/// order (`table.sorted.starts_with(keys)`). Processes one run at a time with zero hash
/// table, zero scatter, and O(1) accumulator state; splits large inputs at run boundaries
/// across Rayon workers.
fn whole_sorted_runs(
    ctx: &Ctx,
    table: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    charged: bool,
    eager: bool,
    report: &mut ExprReport,
) -> Result<Table> {
    ctx.check()?;
    let mut vars = keys.to_vec();
    vars.extend(aggs.iter().map(|(v, _)| *v));
    if table.len == 0 {
        if eager {
            ctx.check_output_rows(0)?;
        }
        let mut out = Table::new(vars);
        out.sorted = keys.to_vec();
        return Ok(out);
    }

    let key_cols: Vec<Option<usize>> = keys.iter().map(|k| table.col_of(*k)).collect();
    let agg_list: Vec<Agg> = aggs.iter().map(|(_, a)| a.clone()).collect();
    let sources = sources_of(&agg_list, &table.vars);

    let expr_charge_bytes = sources
        .iter()
        .filter(|source| matches!(source, Source::Expr(_)))
        .count() as u64
        * (table.len as u64 * 8 + 64);
    let expr_scratch = ctx.charge(expr_charge_bytes)?;
    let computed = sources
        .iter()
        .map(|source| match source {
            Source::Expr(expr) => compute_column(ctx, table, expr, report).map(Some),
            _ => Ok(None),
        })
        .collect::<Result<Vec<Option<Vec<Id>>>>>()?;
    let mut computed_state = Some((computed, expr_scratch));

    if eager && table.len >= super::par::PAR_GROUP_THRESHOLD && rayon::current_num_threads() > 1 {
        let workers = rayon::current_num_threads()
            .min(table.len / crate::sparql::exec::PAR_MIN_LEN)
            .max(1);
        if workers > 1 {
            let mut ranges = Vec::with_capacity(workers);
            let mut prev = 0usize;
            for i in 1..workers {
                let mut pos = (i * table.len) / workers;
                if pos <= prev {
                    continue;
                }
                let mut steps = 0usize;
                while pos < table.len && same_sorted_key(table, &key_cols, pos - 1, pos) {
                    pos += 1;
                    steps += 1;
                    if steps.is_multiple_of(1_024) {
                        ctx.check()?;
                    }
                }
                if pos > prev {
                    ranges.push(prev..pos);
                    prev = pos;
                }
            }
            if prev < table.len {
                ranges.push(prev..table.len);
            }

            if ranges.len() >= 2 {
                let shared_groups = AtomicUsize::new(0);
                let abort = AtomicBool::new(false);
                let computed_ref = &computed_state.as_ref().expect("computed live").0;
                let results: Vec<std::result::Result<SortedChunk, RunErr>> = ranges
                    .par_iter()
                    .map(|range| {
                        let res = fold_sorted_range(
                            ctx,
                            table,
                            range.clone(),
                            &key_cols,
                            &sources,
                            &agg_list,
                            computed_ref,
                            charged,
                            eager,
                            Some(&shared_groups),
                            Some(&abort),
                        );
                        if matches!(res, Err(RunErr::Real(_))) {
                            abort.store(true, Ordering::Relaxed);
                        }
                        res
                    })
                    .collect();

                let mut memory_fallback = false;
                let mut first_err: Option<Error> = None;
                let mut chunks: Vec<SortedChunk> = Vec::with_capacity(results.len());
                for r in results {
                    match r {
                        Ok(chunk) => chunks.push(chunk),
                        Err(RunErr::PeerAborted) => {}
                        Err(RunErr::Real(e)) if memory_refused(&e) => {
                            memory_fallback = true;
                        }
                        Err(RunErr::Real(e)) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                if let Some(err) = first_err {
                    return Err(err);
                }
                if !memory_fallback {
                    // Workers are finished: release computed argument columns and their
                    // scratch BEFORE admitting the concatenated output table so tight
                    // budgets do not suffer avoidable refusals.
                    drop(computed_state.take());
                    let total_groups: usize = chunks.iter().map(|(_, g, _)| *g).sum();
                    let width = vars.len();
                    ctx.check_output_rows(total_groups)?;
                    let concat_bytes = (total_groups as u64)
                        .saturating_mul(width as u64)
                        .saturating_mul(size_of::<Id>() as u64);
                    let concat_charge = if charged {
                        match ctx.charge(concat_bytes) {
                            Ok(c) => Some(c),
                            Err(e) if memory_refused(&e) => {
                                memory_fallback = true;
                                None
                            }
                            Err(e) => return Err(e),
                        }
                    } else {
                        None
                    };
                    if !memory_fallback {
                        let mut out = Table::new(vars.clone());
                        for col in &mut out.cols {
                            col.reserve_exact(total_groups);
                        }
                        for (chunk_cols, _, chunk_mem) in chunks {
                            for (dst, src) in out.cols.iter_mut().zip(chunk_cols) {
                                for slice in src.chunks(4_096) {
                                    ctx.check()?;
                                    dst.extend_from_slice(slice);
                                }
                            }
                            drop(chunk_mem);
                        }
                        drop(concat_charge);
                        ctx.check_output(total_groups, width)?;
                        out.len = total_groups;
                        out.sorted = keys.to_vec();
                        return Ok(out);
                    }
                }
                // Parallel hit a memory limit during worker fold or assembly: drop worker
                // buffers and fall back to sequential sorted-run execution.
                drop(chunks);
            }
        }
    }

    let (computed, expr_scratch) = match computed_state.take() {
        Some(pair) => pair,
        None => {
            let scratch = ctx.charge(expr_charge_bytes)?;
            let mut scratch_report = ExprReport::default();
            let cols = sources
                .iter()
                .map(|source| match source {
                    Source::Expr(expr) => {
                        compute_column(ctx, table, expr, &mut scratch_report).map(Some)
                    }
                    _ => Ok(None),
                })
                .collect::<Result<Vec<Option<Vec<Id>>>>>()?;
            (cols, scratch)
        }
    };

    let (cols, groups, out_memory) = fold_sorted_range(
        ctx,
        table,
        0..table.len,
        &key_cols,
        &sources,
        &agg_list,
        &computed,
        charged,
        eager,
        None,
        None,
    )
    .map_err(|e| match e {
        RunErr::Real(err) => err,
        RunErr::PeerAborted => Error::Cancelled,
    })?;
    drop(computed);
    drop(expr_scratch);
    drop(out_memory);
    if eager {
        ctx.check_output(groups, vars.len())?;
    }
    Ok(Table {
        vars,
        cols,
        len: groups,
        sorted: keys.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::value::Value;
    use crate::store::Store;
    use oxrdf::{Literal, NamedNode, Term};
    use oxsdatatypes::{Decimal, Double, Float};
    use std::sync::atomic::AtomicBool;

    fn test_ctx() -> Ctx {
        let store = Store::in_memory(Default::default());
        Ctx::new(store.snapshot())
    }

    #[test]
    fn encrypted_group_partition_stays_charged_until_its_reader_drops() {
        let dir = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 1 << 30,
            query_bytes: 1 << 30,
            min_free_bytes: 0,
            encrypted: true,
        })
        .unwrap();
        let mut ctx = test_ctx();
        ctx.spill = Some(Arc::new(spill.query(None)));
        let ctx = ctx.into_shared();
        let baseline = ctx.live_bytes();
        let mut grouping = Grouping::new(&ctx, &[0], &[], &[0], true, true).unwrap();
        let mut table = Table::new(vec![0]);
        table.cols[0].push(Id::UNDEF);
        table.len = 1;
        let before = ctx.live_bytes();
        grouping.pass_on(&ctx, &table, &[PASSED], 1).unwrap();
        grouping.end_input().unwrap();
        let file = ctx.spill.as_ref().unwrap().file_key_bytes()
            + (size_of::<SpillRun>() + 2 * size_of::<usize>()) as u64;
        assert_eq!(ctx.live_bytes() - before, grouping.pending.bytes() + file);
        let reader = grouping.next_pass(&ctx).unwrap().unwrap();
        drop(grouping);
        assert_eq!(ctx.live_bytes() - baseline, file);
        drop(reader);
        assert_eq!(ctx.live_bytes(), baseline);
    }

    fn make_agg(func: AggregateFunction, expr: Option<Expr>, distinct: bool) -> Agg {
        Agg {
            func,
            expr,
            distinct,
            fold: None,
            registered: None,
        }
    }

    #[test]
    fn multiple_spill_counts_admit_growth_and_old_vector_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 64 << 20,
            query_bytes: 64 << 20,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let mut ctx = test_ctx();
        ctx.mem_limit = 256 << 10;
        ctx.spill = Some(Arc::new(spill.query(None)));
        ctx.enable_cursor_accounting().unwrap();
        let ctx = ctx.into_shared();
        let key = ctx.var("k");
        let val = ctx.var("v");
        let aggs: Vec<_> = (0..4)
            .map(|i| {
                (
                    ctx.var(&format!("a{i}")),
                    make_agg(AggregateFunction::Count, Some(Expr::Var(val)), true),
                )
            })
            .collect();
        let baseline = ctx.live_bytes();
        let mut group = Grouping::new(&ctx, &[key], &aggs, &[key, val], true, true).unwrap();
        for i in 0..1024 {
            group.insert(&ctx, &[Id::bnode(i)]).unwrap();
        }
        assert_eq!(group.memory.bytes - group.memory.base, 4 * 1024 * 8);
        assert!(group.accs.iter().all(|a| a.init_overlap(1) == 1024 * 8));
        group.memory.trim().unwrap();
        let hold = ctx.charge(ctx.memory_room() - 4 * 1024 * 8).unwrap();
        assert!(group.insert(&ctx, &[Id::bnode(1024)]).is_err());
        assert_eq!(group.groups, 1024);
        drop(hold);
        drop(group);
        assert!(ctx.mem_peak() <= ctx.mem_limit);
        assert_eq!(ctx.live_bytes(), baseline);
    }

    #[test]
    fn spilling_count_distinct_ignores_unbound_and_counts_whole_rows() {
        let dir = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 64 << 20,
            query_bytes: 64 << 20,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let mut ctx = test_ctx();
        ctx.mem_limit = 512 << 10;
        ctx.spill = Some(Arc::new(spill.query(None)));
        ctx.enable_cursor_accounting().unwrap();
        let ctx = ctx.into_shared();
        let key = ctx.var("k");
        let val = ctx.var("v");
        let a = ctx.var("a");
        let b = ctx.var("b");
        let aggs = [
            (
                a,
                make_agg(AggregateFunction::Count, Some(Expr::Var(val)), true),
            ),
            (b, make_agg(AggregateFunction::Count, None, true)),
        ];
        let mut grouping = Grouping::new(&ctx, &[key], &aggs, &[key, val], true, true).unwrap();
        grouping.start_pass(&ctx);
        for batch in 0..80 {
            let mut t = Table::new(vec![key, val]);
            for row in 0..256 {
                let i = batch * 256 + row;
                let v = if i % 4097 == 0 {
                    Id::UNDEF
                } else {
                    Id::bnode(i % 4097)
                };
                t.push_row(&[Id::bnode(i % 2), v]);
            }
            grouping.add(&ctx, &t, &mut ExprReport::default()).unwrap();
        }
        grouping.end_input().unwrap();
        for _ in 0..2 {
            let t = grouping.output(&ctx, &[key, a, b], 1).unwrap().unwrap();
            assert_eq!(t.cols[1], [Id::from_i64(4096).unwrap()]);
            assert_eq!(t.cols[2], [Id::from_i64(4097).unwrap()]);
        }
        let query = ctx.spill.as_ref().unwrap();
        assert!(query.files() > 1);
        assert_eq!(grouping.spilled, query.written_bytes());
        assert!(grouping.passes >= 2);
        drop(grouping);
        assert_eq!(spill.reserved_bytes(), 0);
    }

    fn assert_sorted_matches_hash(
        ctx: &Ctx,
        table: &Table,
        keys: &[VarId],
        aggs: &[(VarId, Agg)],
        charged: bool,
    ) -> Table {
        assert!(table.sorted.starts_with(keys));
        let mut unsorted = table.clone();
        unsorted.sorted.clear();

        let mut r_sorted = ExprReport::default();
        let out_sorted = whole(ctx, table, keys, aggs, charged, true, &mut r_sorted).unwrap();
        let mut r_hash = ExprReport::default();
        let out_hash = whole(ctx, &unsorted, keys, aggs, charged, true, &mut r_hash).unwrap();

        assert_eq!(out_sorted.vars, out_hash.vars);
        assert_eq!(out_sorted.len, out_hash.len);
        assert_eq!(out_sorted.cols, out_hash.cols);
        assert_eq!(out_sorted.sorted, keys);
        out_sorted
    }

    #[test]
    fn sorted_run_empty_input_and_undef_keys() {
        let ctx = test_ctx();
        let aggs = vec![
            (10, make_agg(AggregateFunction::Count, None, false)),
            (
                11,
                make_agg(AggregateFunction::Count, Some(Expr::Var(2)), false),
            ),
            (
                12,
                make_agg(AggregateFunction::Sum, Some(Expr::Var(2)), false),
            ),
            (
                13,
                make_agg(AggregateFunction::Avg, Some(Expr::Var(2)), false),
            ),
        ];

        // Empty input with 1 key and 2 keys -> 0 output rows.
        for keys in [vec![0u32], vec![0u32, 1u32]] {
            let mut empty = Table::new(vec![0, 1, 2]);
            empty.sorted = keys.clone();
            let out = assert_sorted_matches_hash(&ctx, &empty, &keys, &aggs, true);
            assert_eq!(out.len, 0);
        }

        // UNDEF keys (all UNDEF, mixed UNDEF + bound, multi-key with UNDEF, unbound key var).
        let i1 = ctx.intern_value(&Value::Integer(1.into()));
        let i2 = ctx.intern_value(&Value::Integer(2.into()));
        let i10 = ctx.intern_value(&Value::Integer(10.into()));
        let mut t = Table::new(vec![0, 1, 2]);
        t.push_row(&[Id::UNDEF, Id::UNDEF, i1]);
        t.push_row(&[Id::UNDEF, Id::UNDEF, i2]);
        t.push_row(&[Id::UNDEF, i1, i10]);
        t.push_row(&[i1, Id::UNDEF, i10]);
        t.push_row(&[i1, i1, i2]);
        t.push_row(&[i1, i1, Id::UNDEF]);
        t.sort_by_vars(&[0, 1]);

        let out_1 = assert_sorted_matches_hash(&ctx, &t, &[0], &aggs, true);
        assert_eq!(out_1.len, 2);
        let out_2 = assert_sorted_matches_hash(&ctx, &t, &[0, 1], &aggs, true);
        assert_eq!(out_2.len, 4);

        // Unbound key variable (var 99 not in table.vars).
        let mut t_unbound = t.clone();
        t_unbound.sorted = vec![0, 99];
        assert_sorted_matches_hash(&ctx, &t_unbound, &[0, 99], &aggs, true);
    }

    #[test]
    fn sorted_run_mixed_numeric_types_overflow_and_type_errors() {
        let ctx = test_ctx();
        let k_int = ctx.intern_value(&Value::Integer(1.into()));
        let k_dec = ctx.intern_value(&Value::Decimal("1.0".parse::<Decimal>().unwrap()));
        let k_dbl = ctx.intern_value(&Value::Double(Double::from(1.0f64)));
        let k_noncanon = ctx
            .try_intern_term(&Term::Literal(Literal::new_typed_literal(
                "01",
                oxrdf::vocab::xsd::INTEGER,
            )))
            .unwrap();
        let k_iri = ctx
            .try_intern_term(&Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/k",
            )))
            .unwrap();
        let k_str = ctx.intern_value(&Value::Str("alpha".into()));

        let i1 = ctx.intern_value(&Value::Integer(1.into()));
        let i_neg = ctx.intern_value(&Value::Integer((-5).into()));
        let i_max = ctx.intern_value(&Value::Integer(i64::MAX.into()));
        let i_min = ctx.intern_value(&Value::Integer(i64::MIN.into()));
        let d_half = ctx.intern_value(&Value::Decimal("0.5".parse::<Decimal>().unwrap()));
        let dbl_2 = ctx.intern_value(&Value::Double(Double::from(2.5f64)));
        let dbl_neg0 = ctx.intern_value(&Value::Double(Double::from(-0.0f64)));
        let flt = ctx.intern_value(&Value::Float(Float::from(1.25f32)));
        let err_str = ctx.intern_value(&Value::Str("oops".into()));

        let mut t = Table::new(vec![0, 1]);
        // Group k_int: integer overflow (i64::MAX + 1)
        t.push_row(&[k_int, i_max]);
        t.push_row(&[k_int, i1]);
        // Group k_dec: mixed numeric types (int + decimal + double + float)
        t.push_row(&[k_dec, i1]);
        t.push_row(&[k_dec, d_half]);
        t.push_row(&[k_dec, dbl_2]);
        t.push_row(&[k_dec, flt]);
        // Group k_dbl: pure doubles including -0.0
        t.push_row(&[k_dbl, dbl_neg0]);
        t.push_row(&[k_dbl, dbl_2]);
        // Group k_noncanon: negative overflow (i64::MIN + -5)
        t.push_row(&[k_noncanon, i_min]);
        t.push_row(&[k_noncanon, i_neg]);
        // Group k_iri: type error (non-numeric string in SUM/AVG)
        t.push_row(&[k_iri, i1]);
        t.push_row(&[k_iri, err_str]);
        // Group k_str: UNDEF values in SUM/AVG
        t.push_row(&[k_str, Id::UNDEF]);
        t.push_row(&[k_str, Id::UNDEF]);
        // Group UNDEF: normal integers
        t.push_row(&[Id::UNDEF, i1]);
        t.push_row(&[Id::UNDEF, i_neg]);
        t.sort_by_vars(&[0]);

        let aggs = vec![
            (10, make_agg(AggregateFunction::Count, None, false)),
            (
                11,
                make_agg(AggregateFunction::Count, Some(Expr::Var(1)), false),
            ),
            (
                12,
                make_agg(AggregateFunction::Sum, Some(Expr::Var(1)), false),
            ),
            (
                13,
                make_agg(AggregateFunction::Avg, Some(Expr::Var(1)), false),
            ),
            (
                14,
                make_agg(AggregateFunction::Min, Some(Expr::Var(1)), false),
            ),
            (
                15,
                make_agg(AggregateFunction::Max, Some(Expr::Var(1)), false),
            ),
            (
                16,
                make_agg(AggregateFunction::Sample, Some(Expr::Var(1)), false),
            ),
            (
                17,
                make_agg(
                    AggregateFunction::GroupConcat {
                        separator: Some("|".into()),
                    },
                    Some(Expr::Var(1)),
                    false,
                ),
            ),
            (
                18,
                make_agg(AggregateFunction::Count, Some(Expr::Var(1)), true),
            ),
            (
                19,
                make_agg(AggregateFunction::Sum, Some(Expr::Var(1)), true),
            ),
            // Unbound aggregate column (var 77 not in table.vars)
            (
                20,
                make_agg(AggregateFunction::Sum, Some(Expr::Var(77)), false),
            ),
            (
                21,
                make_agg(AggregateFunction::Avg, Some(Expr::Var(77)), false),
            ),
        ];

        // Distinct RDF terms (1, 1.0, 1.0e0, "01"^^xsd:integer, IRI, str, UNDEF) = 7 groups.
        let out = assert_sorted_matches_hash(&ctx, &t, &[0], &aggs, true);
        assert_eq!(out.len, 7);
    }

    #[test]
    fn sorted_run_high_cardinality_and_parallel_runs() {
        let ctx = test_ctx();
        let aggs = vec![
            (10, make_agg(AggregateFunction::Count, None, false)),
            (
                11,
                make_agg(AggregateFunction::Count, Some(Expr::Var(1)), false),
            ),
            (
                12,
                make_agg(AggregateFunction::Sum, Some(Expr::Var(1)), false),
            ),
            (
                13,
                make_agg(AggregateFunction::Avg, Some(Expr::Var(1)), false),
            ),
            (
                14,
                make_agg(AggregateFunction::Sum, Some(Expr::Var(2)), false),
            ),
            (
                15,
                make_agg(AggregateFunction::Avg, Some(Expr::Var(2)), false),
            ),
        ];

        // 24,000 rows (> PAR_GROUP_THRESHOLD), 12,000 high-cardinality sorted groups.
        let mut t = Table::new(vec![0, 1, 2]);
        for g in 0..12_000i64 {
            let k = Id::from_i64(g).unwrap();
            let v1 = Id::from_i64((g % 97) - 40).unwrap();
            let v2 = if g % 11 == 0 {
                Id::UNDEF
            } else {
                Id::from_i64(g % 13).unwrap()
            };
            let d1 = ctx.intern_value(&Value::Double(Double::from((g % 100) as f64 + 0.5)));
            let d2 = ctx.intern_value(&Value::Double(Double::from(1.25f64)));
            t.push_row(&[k, v1, d1]);
            t.push_row(&[k, v2, d2]);
        }
        t.sort_by_vars(&[0]);

        let pool4 = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let pool1 = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();

        let out_par = pool4.install(|| assert_sorted_matches_hash(&ctx, &t, &[0], &aggs, true));
        let out_seq = pool1.install(|| assert_sorted_matches_hash(&ctx, &t, &[0], &aggs, true));
        assert_eq!(out_par.len, 12_000);
        assert_eq!(out_par.cols, out_seq.cols);

        // Skewed run crossing worker split boundary (5,000-row run in the middle).
        let mut skewed = Table::new(vec![0, 1, 2]);
        for i in 0..10_000i64 {
            let k = Id::from_i64(i).unwrap();
            let v = Id::from_i64(i % 19).unwrap();
            let d = ctx.intern_value(&Value::Double(Double::from(0.5f64)));
            skewed.push_row(&[k, v, d]);
        }
        let mid_key = Id::from_i64(10_000).unwrap();
        let d_mid = ctx.intern_value(&Value::Double(Double::from(0.25f64)));
        for i in 0..5_000i64 {
            skewed.push_row(&[mid_key, Id::from_i64(i % 7).unwrap(), d_mid]);
        }
        for i in 10_001..20_000i64 {
            let k = Id::from_i64(i).unwrap();
            let v = Id::from_i64(i % 23).unwrap();
            skewed.push_row(&[k, v, d_mid]);
        }
        skewed.sort_by_vars(&[0]);
        let out_skewed =
            pool4.install(|| assert_sorted_matches_hash(&ctx, &skewed, &[0], &aggs, true));
        assert_eq!(out_skewed.len, 20_000);

        // Single giant run (all 20,000 rows share one key -> ranges.len() == 1 path).
        let mut single = Table::new(vec![0, 1, 2]);
        let one_key = Id::from_i64(42).unwrap();
        for i in 0..20_000i64 {
            single.push_row(&[one_key, Id::from_i64(i % 11).unwrap(), d_mid]);
        }
        single.sorted = vec![0];
        let out_single =
            pool4.install(|| assert_sorted_matches_hash(&ctx, &single, &[0], &aggs, true));
        assert_eq!(out_single.len, 1);
    }

    #[test]
    fn sorted_run_cancellation_and_tight_memory_budgets() {
        let store = Store::in_memory(Default::default());
        let snap = store.snapshot();
        let aggs = vec![
            (10, make_agg(AggregateFunction::Count, None, false)),
            (
                11,
                make_agg(AggregateFunction::Sum, Some(Expr::Var(1)), false),
            ),
        ];

        let mut t = Table::new(vec![0, 1]);
        for g in 0..20_000i64 {
            t.push_row(&[Id::from_i64(g).unwrap(), Id::from_i64(g % 7).unwrap()]);
        }
        t.sort_by_vars(&[0]);

        // Cancellation returns Error::Cancelled cleanly.
        let mut cancelled_ctx = Ctx::new(snap.clone());
        cancelled_ctx.cancel = Arc::new(AtomicBool::new(true));
        let mut report = ExprReport::default();
        let err = whole(&cancelled_ctx, &t, &[0], &aggs, true, true, &mut report).unwrap_err();
        assert!(matches!(err, Error::Cancelled), "got {err:?}");

        // Tight memory budget (attached owner!) that cannot hold even 1 output refuses
        // with BudgetExceeded(Memory) — never masked by a peer returning Cancelled.
        let pool4 = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        for _ in 0..4 {
            let mut tiny_ctx = Ctx::new(snap.clone());
            tiny_ctx.mem_limit = 256 * 1024;
            let tiny_ctx = Arc::new(tiny_ctx);
            tiny_ctx.attach_owner();
            let baseline = tiny_ctx.live_bytes();
            let err = pool4
                .install(|| whole(&tiny_ctx, &t, &[0], &aggs, true, true, &mut report))
                .unwrap_err();
            assert!(
                memory_refused(&err),
                "expected memory refusal (never Cancelled from peer abort), got {err:?}"
            );
            assert_eq!(tiny_ctx.live_bytes(), baseline);
        }

        // Attached Ctx with a tight budget that fits 1 sequential output (~914 KiB peak
        // with Vec capacity doubling) but cannot hold 4 worker chunks + concatenated output
        // simultaneously (~1,266 KiB) falls back cleanly to sequential and succeeds.
        let mut fit_ctx = Ctx::new(snap.clone());
        fit_ctx.mem_limit = 1_100 * 1024;
        let fit_ctx = Arc::new(fit_ctx);
        fit_ctx.attach_owner();
        let fit_baseline = fit_ctx.live_bytes();
        let out = pool4
            .install(|| whole(&fit_ctx, &t, &[0], &aggs, true, true, &mut report))
            .unwrap();
        assert_eq!(out.len, 20_000);
        assert_eq!(out.sorted, vec![0]);
        assert_eq!(fit_ctx.live_bytes(), fit_baseline);

        // Attached Ctx with a computed aggregate argument (`SUM(?v + 1)`): 16,385 one-row
        // groups across 4 workers with a 960 KiB budget fits once `computed`/`expr_scratch`
        // are released before `concat_charge` (~885 KiB) but would refuse if `computed`
        // stayed live (~1,016 KiB) or if sequential retry ran (~1,049 KiB).
        let mut comp_t = Table::new(vec![0, 1]);
        for g in 0..16_385i64 {
            comp_t.push_row(&[Id::from_i64(g).unwrap(), Id::from_i64(g % 7).unwrap()]);
        }
        comp_t.sort_by_vars(&[0]);
        let comp_aggs = vec![
            (10, make_agg(AggregateFunction::Count, None, false)),
            (
                11,
                make_agg(
                    AggregateFunction::Sum,
                    Some(Expr::Arith(
                        Box::new(Expr::Var(1)),
                        Box::new(Expr::Const(Id::from_i64(1).unwrap())),
                        crate::sparql::expr::ArithOp::Add,
                    )),
                    false,
                ),
            ),
        ];
        let mut comp_ctx = Ctx::new(snap.clone());
        let k_var = comp_ctx.var("k");
        let v_var = comp_ctx.var("v");
        debug_assert_eq!((k_var, v_var), (0, 1));
        comp_ctx.mem_limit = 960 * 1024;
        let comp_ctx = Arc::new(comp_ctx);
        comp_ctx.attach_owner();
        let comp_baseline = comp_ctx.live_bytes();
        let comp_out = pool4
            .install(|| {
                whole(
                    &comp_ctx,
                    &comp_t,
                    &[0],
                    &comp_aggs,
                    true,
                    true,
                    &mut report,
                )
            })
            .unwrap();
        assert_eq!(comp_out.len, 16_385);
        assert_eq!(comp_out.sorted, vec![0]);
        assert_eq!(comp_out.cols[2][0], Id::from_i64(1).unwrap());
        assert_eq!(comp_ctx.live_bytes(), comp_baseline);

        // Observable scalar callback in a computed aggregate argument must skip the
        // sorted-run path (which evaluates `compute_column` before output admission) so
        // an eager budget refusal under a 1,200 KiB cap with spill enabled never invokes
        // the callback before spill retry (0 calls on refusal), and a fitting budget
        // evaluates the callback strictly once per row (20,000 calls).
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let mut desc = crate::sparql::extensions::ScalarDescriptor::new(
            "urn:test:obs_inc",
            1..=1,
            move |_: &crate::sparql::extensions::ScalarContext<'_>,
                  args: &[oxrdf::Term]|
                  -> crate::sparql::extensions::ScalarResult {
                seen.fetch_add(1, Ordering::Relaxed);
                let Term::Literal(lit) = &args[0] else {
                    return Ok(Term::Literal(Literal::from(0i64)));
                };
                let n: i64 = lit.value().parse().unwrap_or(0);
                Ok(Term::Literal(Literal::from(n + 1)))
            },
        )
        .unwrap();
        desc.volatility = crate::sparql::extensions::Volatility::Volatile;
        let desc = Arc::new(desc);

        let obs_aggs = vec![
            (10, make_agg(AggregateFunction::Count, None, false)),
            (
                11,
                make_agg(
                    AggregateFunction::Sum,
                    Some(Expr::Call(
                        crate::sparql::expr::Func::Registered(desc),
                        vec![Expr::Var(1)],
                    )),
                    false,
                ),
            ),
        ];

        // 1. Tight 1,200 KiB cap + spill enabled on 20,000 singleton groups:
        //    Both 1-thread and 4-thread skip `whole_sorted_runs` and `par::whole` for
        //    observable `Source::Expr` arguments, routing to sequential `Grouping::add`
        //    which refuses on memory BEFORE calling `compute_column` (0 callback calls).
        let spill_dir = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: spill_dir.path().to_path_buf(),
            max_bytes: 64 << 20,
            query_bytes: 64 << 20,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let pool1 = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        for (threads, pool) in [(1usize, &pool1), (4usize, &pool4)] {
            let mut obs_spill_ctx = Ctx::new(snap.clone());
            let ok_var = obs_spill_ctx.var("k");
            let ov_var = obs_spill_ctx.var("v");
            debug_assert_eq!((ok_var, ov_var), (0, 1));
            obs_spill_ctx.calls_extensions = true;
            obs_spill_ctx.extension_failure = Some(Default::default());
            obs_spill_ctx.mem_limit = 1_200 * 1024;
            obs_spill_ctx.spill = Some(Arc::new(spill.query(None)));
            let obs_spill_ctx = Arc::new(obs_spill_ctx);
            obs_spill_ctx.attach_owner();
            let obs_err = pool
                .install(|| whole(&obs_spill_ctx, &t, &[0], &obs_aggs, true, true, &mut report))
                .unwrap_err();
            assert!(
                memory_refused(&obs_err),
                "expected memory refusal on {threads} threads, got {obs_err:?}"
            );
            assert_eq!(
                calls.load(Ordering::Relaxed),
                0,
                "volatile callback must not run before eager memory refusal on {threads} threads"
            );
        }

        // 2. Full spilling Grouping retry after eager refusal evaluates the volatile
        //    callback strictly once per input row (20,000 calls across all passes).
        let mut obs_retry_ctx = Ctx::new(snap.clone());
        let ok_var_r = obs_retry_ctx.var("k");
        let ov_var_r = obs_retry_ctx.var("v");
        debug_assert_eq!((ok_var_r, ov_var_r), (0, 1));
        obs_retry_ctx.calls_extensions = true;
        obs_retry_ctx.extension_failure = Some(Default::default());
        obs_retry_ctx.mem_limit = 2 << 20;
        obs_retry_ctx.spill = Some(Arc::new(spill.query(None)));
        let obs_retry_ctx = Arc::new(obs_retry_ctx);
        obs_retry_ctx.attach_owner();
        let out_vars = [0u32, 10, 11];
        let mut spilling =
            Grouping::new(&obs_retry_ctx, &[0], &obs_aggs, &t.vars, true, true).unwrap();
        spilling.start_pass(&obs_retry_ctx);
        spilling.add(&obs_retry_ctx, &t, &mut report).unwrap();
        spilling.end_input().unwrap();
        let mut total_emitted = 0usize;
        loop {
            while let Some(batch) = spilling.output(&obs_retry_ctx, &out_vars, 4_096).unwrap() {
                total_emitted += batch.len;
            }
            let Some(mut reader) = spilling.next_pass(&obs_retry_ctx).unwrap() else {
                break;
            };
            spilling.start_pass(&obs_retry_ctx);
            while let Some((cols, len)) = reader.next_frame().unwrap() {
                let chunk = Table {
                    vars: t.vars.clone(),
                    cols,
                    len,
                    sorted: Vec::new(),
                };
                spilling.add(&obs_retry_ctx, &chunk, &mut report).unwrap();
            }
            spilling.end_input().unwrap();
        }
        assert_eq!(total_emitted, 20_000);
        assert!(spilling.spilled > 0, "expected spilling passes");
        assert_eq!(
            calls.load(Ordering::Relaxed),
            20_000,
            "spilling retry must evaluate volatile callback strictly once per input row"
        );

        // 3. Fitting budget on 20,000 singleton groups: callback runs strictly once per row.
        calls.store(0, Ordering::Relaxed);
        let mut obs_ok_ctx = Ctx::new(snap.clone());
        let ok_var2 = obs_ok_ctx.var("k");
        let ov_var2 = obs_ok_ctx.var("v");
        debug_assert_eq!((ok_var2, ov_var2), (0, 1));
        obs_ok_ctx.calls_extensions = true;
        obs_ok_ctx.extension_failure = Some(Default::default());
        obs_ok_ctx.mem_limit = 16 << 20;
        let obs_ok_ctx = Arc::new(obs_ok_ctx);
        obs_ok_ctx.attach_owner();
        let obs_out = pool4
            .install(|| whole(&obs_ok_ctx, &t, &[0], &obs_aggs, true, true, &mut report))
            .unwrap();
        assert_eq!(obs_out.len, 20_000);
        assert_eq!(calls.load(Ordering::Relaxed), 20_000);

        // NaN canonicalization in sorted-run fast path: [INF, -INF] must produce the exact
        // same canonical NaN Id as the generic hash path.
        let nan_ctx = Ctx::new(snap);
        let pos_inf = nan_ctx.intern_value(&Value::Double(Double::from(f64::INFINITY)));
        let neg_inf = nan_ctx.intern_value(&Value::Double(Double::from(f64::NEG_INFINITY)));
        let mut nan_t = Table::new(vec![0, 1]);
        nan_t.push_row(&[Id::from_i64(1).unwrap(), pos_inf]);
        nan_t.push_row(&[Id::from_i64(1).unwrap(), neg_inf]);
        nan_t.sort_by_vars(&[0]);
        let nan_aggs = vec![
            (
                10,
                make_agg(AggregateFunction::Sum, Some(Expr::Var(1)), false),
            ),
            (
                11,
                make_agg(AggregateFunction::Avg, Some(Expr::Var(1)), false),
            ),
        ];
        assert_sorted_matches_hash(&nan_ctx, &nan_t, &[0], &nan_aggs, true);
    }

    #[test]
    fn scaled_aggregate_arguments_match_generic_on_promotions_and_overflow() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let x = ctx.var("x");
        let mut table = Table::new(vec![x]);
        table.cols[0] = (-1024..1024).map(|n| Id::from_i64(n).unwrap()).collect();
        table.len = table.cols[0].len();
        let expr = Expr::Arith(
            Box::new(Expr::Var(x)),
            Box::new(Expr::Const(Id::from_i64(32).unwrap())),
            crate::sparql::expr::ArithOp::Mul,
        );
        for last in [
            Id::from_i64(123).unwrap(),
            Id::UNDEF,
            Id::from_i64(1 << 58).unwrap(),
            ctx.intern_term(&oxrdf::Term::Literal(oxrdf::Literal::from(1.5f64))),
        ] {
            *table.cols[0].last_mut().unwrap() = last;
            let expected = crate::sparql::exec::compute_column(
                &ctx,
                &table,
                &expr,
                &mut ExprReport::default(),
            )
            .unwrap();
            assert_eq!(
                compute_column(&ctx, &table, &expr, &mut ExprReport::default()).unwrap(),
                expected
            );
        }
    }
}
