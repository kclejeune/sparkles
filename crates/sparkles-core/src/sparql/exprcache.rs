//! Pure expressions evaluated once per distinct input value.
//!
//! An expression that reads one variable and is pure within a query has one result per
//! term of that variable, so it is evaluated once per distinct id of the variable's
//! column, and every row reads its result from there. FILTER conjuncts, BIND, ORDER BY
//! keys and aggregate arguments use it (GROUP BY on an expression is a BIND first).
//!
//! * Pure within a query: no RAND, UUID, STRUUID, BNODE (a fresh node per call, or one
//!   per solution), their volatile ARQ aliases, dynamic calls or EXISTS (correlated
//!   with the whole row). NOW and the base IRI are
//!   fixed for a query, and the rest of the context (snapshot, dataset, decoded values,
//!   the geometry memo of `geof:` functions) is too.
//! * Ids identify terms: an id is decoded the same way on every row (inline ids are
//!   canonical numerals, vocabulary, delta and query-local ids each name one stored key,
//!   with its datatype, language and direction), so the result of a distinct id — an
//!   error included — is the result of every row holding it. Errors keep their meaning
//!   for the operator: a failed FILTER test, an unbound BIND, an error ORDER BY key.
//!
//! Admission bounds the cost when values hardly repeat: rows in runs of equal ids are
//! counted exactly, and other repeats are estimated from a sample (Chao1). Below half
//! the rows in expected repeats, the expression runs row by row as before; after the
//! exact distinct count, more than three quarters distinct does too. The distinct values
//! and each row's index into them are the cache: at most one entry per input row, charged
//! to the query's memory budget while they are built.

use super::ctx::{Charge, Ctx, RetainedCharge};
use super::exec::PAR_MIN_LEN;
use super::expr::{Expr, Func, needs_values};
use super::table::{Table, VarId};
use crate::error::Result;
use crate::id::{Id, Tag};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::Function;

/// Smallest input that is worth the distinct pass.
pub const MIN_ROWS: usize = 1024;
/// Rows sampled to estimate how many distinct values a column holds.
const SAMPLE: usize = 4096;
/// Most distinct values (estimated) that are collected by hashing instead of sorting a
/// copy of the column.
const HASH_DISTINCT: usize = 1 << 14;
/// Sorted distinct dictionary ids that one parallel task of [`decode_in_pieces`] locates in
/// the numeric column and decodes. Parallel decoding needs at least two pieces.
const DECODE_PIECE: usize = 4096;

/// What one operator's expressions did, for EXPLAIN.
#[derive(Default, Debug)]
pub struct Report(Vec<Entry>, Vec<Decided>, Option<(usize, usize)>);

/// Comparisons with constants that the ids of a column decided (see `rangemask`).
#[derive(Debug)]
struct Decided {
    expr: String,
    rows: usize,
    /// the rows whose values had to be evaluated
    tested: usize,
}

#[derive(Debug)]
struct Entry {
    expr: String,
    rows: usize,
    /// distinct values evaluated, or why the expression ran row by row
    outcome: std::result::Result<usize, String>,
}

impl Report {
    pub fn extend(&mut self, other: Report) {
        self.0.extend(other.0);
        self.1.extend(other.1);
        self.2 = other.2.or(self.2);
    }

    /// The rows and exact distinct input keys of the last batch whose keys a cursor's
    /// per-batch distinct pass counted, accepted or not.
    pub(super) fn counted(&self) -> Option<(usize, usize)> {
        self.2
    }

    /// Record that the ids of a column decided the comparisons `exprs` on `rows` rows,
    /// except for `tested` rows that were evaluated.
    pub(super) fn decided(&mut self, ctx: &Ctx, exprs: &[Expr], rows: usize, tested: usize) {
        let expr = exprs
            .iter()
            .map(|e| e.display(ctx))
            .collect::<Vec<_>>()
            .join(" && ");
        self.1.push(Decided { expr, rows, tested });
    }

    /// `[decided on ids: …]` and `[expr cache: …]` for the operator's description.
    pub fn note(&self) -> Option<String> {
        let ids = (!self.1.is_empty()).then(|| {
            let parts: Vec<String> = self
                .1
                .iter()
                .map(|d| format!("{} for {} of {} rows", d.expr, d.rows - d.tested, d.rows))
                .collect();
            format!("[decided on ids: {}]", parts.join("; "))
        });
        let cache = self.cache_note();
        match (ids, cache) {
            (Some(a), Some(b)) => Some(format!("{a} {b}")),
            (a, b) => a.or(b),
        }
    }

    fn cache_note(&self) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        let parts: Vec<String> = self
            .0
            .iter()
            .map(|e| match &e.outcome {
                Ok(d) => format!("{} once per {d} distinct of {} rows", e.expr, e.rows),
                Err(why) => format!("{} row by row: {why}", e.expr),
            })
            .collect();
        Some(format!("[expr cache: {}]", parts.join("; ")))
    }

    /// Reuse counters: rows answered from an earlier evaluation (`exprCacheHits`),
    /// evaluations (`exprCacheMisses`) and expressions left to row-by-row evaluation.
    pub fn counters(&self) -> Option<serde_json::Map<String, serde_json::Value>> {
        if self.0.is_empty() {
            return None;
        }
        let (mut hits, mut misses, mut skipped) = (0u64, 0u64, 0u64);
        for e in &self.0 {
            match e.outcome {
                Ok(d) => {
                    hits += (e.rows - d) as u64;
                    misses += d as u64;
                }
                Err(_) => skipped += 1,
            }
        }
        let mut m = serde_json::Map::new();
        m.insert("exprCacheHits".into(), hits.into());
        m.insert("exprCacheMisses".into(), misses.into());
        m.insert("exprCacheSkipped".into(), skipped.into());
        Some(m)
    }

    fn push(
        &mut self,
        ctx: &Ctx,
        exprs: &[&Expr],
        rows: usize,
        outcome: std::result::Result<usize, String>,
    ) {
        let expr = exprs
            .iter()
            .map(|e| e.display(ctx))
            .collect::<Vec<_>>()
            .join(" && ");
        self.0.push(Entry {
            expr,
            rows,
            outcome,
        });
    }
}

/// Why `e` may differ between two evaluations on the same input, if it may.
pub fn impurity(e: &Expr) -> Option<&'static str> {
    impurity_with(e, &|_| Some("EXISTS"))
}

/// The conjuncts of `e` that may run apart from each other. A conjunction that a query
/// with the right to remove cached SERVICE results can observe stays whole, so that
/// `se:cacheRm` runs on every row that the conjuncts before it pass.
pub(super) fn separable(ctx: &Ctx, e: Expr) -> Vec<Expr> {
    if ctx.service_cache_mgmt && observable(ctx, &e).is_some() {
        vec![e]
    } else {
        e.conjuncts()
    }
}

/// Whether evaluation on the same row can be retried after a handoff.
pub(super) fn repeatable(e: &Expr) -> bool {
    impurity(e).is_none()
}

/// Why the order or the grouping of the rows that `e` is evaluated on can be observed
/// in a query on `ctx`, if it can. The query references a registered scalar, aggregate
/// or property function anywhere, or `e` calls a function with side effects or one
/// whose value differs from call to call, the system's timezone included. An EXISTS is
/// passed over unless its pattern holds such a call or a SERVICE or references a
/// registration, and the calls beside it are still found.
///
/// The registry answers for the registrations
/// ([`super::extensions::ExtensionRegistry::references`]), which is what the planner
/// resolves a callback from, so no shape of pattern has to be listed here for them.
/// `ctx.calls_extensions` is that answer for the whole query, and the EXISTS patterns
/// are asked again for a context that plans a pattern without that flag.
pub fn observable(ctx: &Ctx, e: &Expr) -> Option<&'static str> {
    if ctx.calls_extensions {
        return Some("a registered extension in the query");
    }
    impurity_with(e, &|spec| {
        (super::cursor::pattern_observable(spec.pattern())
            || ctx
                .extensions
                .as_ref()
                .is_some_and(|r| r.references(spec.pattern())))
        .then_some("a call in an EXISTS")
    })
}

/// [`impurity`] with the caller's classification of EXISTS patterns.
fn impurity_with(
    e: &Expr,
    exists: &dyn Fn(&super::expr::ExistsSpec) -> Option<&'static str>,
) -> Option<&'static str> {
    let impurity = |e: &Expr| impurity_with(e, exists);
    match e {
        Expr::Exists(spec) => exists(spec),
        Expr::Call(Func::Registered(_), _) => Some("application function"),
        Expr::Call(Func::Ext(iri), _) if iri == super::svcfn::CACHE_RM => Some("side effects"),
        Expr::Call(Func::Ext(iri), args) => {
            let afn = iri.strip_prefix(super::expr::AFN);
            match afn {
                Some("uuid") => Some("UUID"),
                Some("struuid") => Some("STRUUID"),
                Some("wait" | "print" | "execTime") => Some("side effects"),
                Some("eval") => Some("dynamic function"),
                Some("system-timezone" | "nowtz") => Some("the system's timezone"),
                _ if iri.strip_prefix(super::expr::FN) == Some("apply") => Some("dynamic function"),
                _ => args.iter().find_map(impurity),
            }
        }
        Expr::Call(Func::Builtin(f), args) => match f {
            Function::Rand => Some("RAND"),
            Function::Uuid => Some("UUID"),
            Function::StrUuid => Some("STRUUID"),
            // a fresh blank node per call, or one per solution (all of its columns)
            Function::BNode => Some("BNODE"),
            _ => args.iter().find_map(impurity),
        },
        Expr::Call(_, l) | Expr::Coalesce(l) => l.iter().find_map(impurity),
        Expr::Or(a, b)
        | Expr::And(a, b)
        | Expr::Eq(a, b)
        | Expr::SameTerm(a, b)
        | Expr::Cmp(a, b, _)
        | Expr::Arith(a, b, _) => impurity(a).or_else(|| impurity(b)),
        Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => impurity(a),
        Expr::In(a, l, _) => impurity(a).or_else(|| l.iter().find_map(impurity)),
        Expr::If(a, b, c) => impurity(a).or_else(|| impurity(b)).or_else(|| impurity(c)),
        Expr::Const(_) | Expr::Lit(..) | Expr::Var(_) | Expr::Bound(_) => None,
    }
}

/// The input of expressions that can be evaluated per value: `Ok(Some(v))` for one
/// variable, `Ok(None)` for none; otherwise why not.
pub(super) fn input(exprs: &[&Expr]) -> std::result::Result<Option<VarId>, String> {
    if let Some(why) = exprs.iter().find_map(|e| impurity(e)) {
        return Err(format!("{why} is evaluated per row"));
    }
    let mut vars = Vec::new();
    for e in exprs {
        e.vars(&mut vars);
    }
    vars.sort_unstable();
    vars.dedup();
    match vars.as_slice() {
        [] => Ok(None),
        [v] => Ok(Some(*v)),
        vs => Err(format!("reads {} variables", vs.len())),
    }
}

impl PerValue<Option<super::value::Value>> {
    /// One value per row of a dictionary decoding, whose slot 0 is the unbound sentinel
    /// of the rows it did not decode. The values move to their rows when no two rows
    /// share one, and are cloned otherwise. The charge goes with `self`, so the caller
    /// charges the rows' values before it drops what this returns with.
    pub(super) fn sentinel_rows(&mut self) -> Vec<Option<super::value::Value>> {
        let Some(slot) = &self.slot else {
            return std::mem::take(&mut self.vals);
        };
        let decoded = slot.iter().filter(|&&s| s != 0).count();
        if decoded + 1 == self.vals.len() {
            // every decoded row holds a different term
            slot.iter().map(|&s| self.vals[s as usize].take()).collect()
        } else {
            slot.iter()
                .map(|&s| self.vals[s as usize].clone())
                .collect()
        }
    }
}

/// Results per distinct input value and each row's index into them.
pub struct PerValue<T> {
    pub vals: Vec<T>,
    /// `None`: one value for every row
    slot: Option<Vec<u32>>,
    _charge: Option<super::ctx::RetainedCharge>,
}

impl<T> PerValue<T> {
    #[inline]
    pub fn get(&self, row: usize) -> &T {
        match &self.slot {
            Some(s) => &self.vals[s[row] as usize],
            None => &self.vals[0],
        }
    }

    /// The index into `vals` of a row's result.
    #[inline]
    pub fn index(&self, row: usize) -> usize {
        self.slot.as_ref().map_or(0, |s| s[row] as usize)
    }

    /// The per-row results.
    pub fn rows(&self, n: usize) -> Vec<T>
    where
        T: Clone + Send + Sync,
    {
        match &self.slot {
            Some(s) => s
                .par_iter()
                .with_min_len(PAR_MIN_LEN)
                .map(|&j| self.vals[j as usize].clone())
                .collect(),
            None => vec![self.vals[0].clone(); n],
        }
    }
}

/// Per-row results, or results per distinct value.
pub enum Column<T> {
    Rows {
        vals: Vec<T>,
        _charge: Option<super::ctx::RetainedCharge>,
    },
    Values(PerValue<T>),
}

impl<T> Column<T> {
    #[inline]
    pub fn get(&self, row: usize) -> &T {
        match self {
            Column::Rows { vals: v, .. } => &v[row],
            Column::Values(p) => p.get(row),
        }
    }

    /// The number of distinct results when the column stores one per distinct input
    /// value, which [`Column::index`] then numbers.
    pub fn distinct(&self) -> Option<usize> {
        match self {
            Column::Rows { .. } => None,
            Column::Values(p) => Some(p.vals.len()),
        }
    }

    /// The index of a row's result among the distinct results (see [`Column::distinct`]).
    #[inline]
    pub fn index(&self, row: usize) -> usize {
        match self {
            Column::Rows { .. } => row,
            Column::Values(p) => p.index(row),
        }
    }

    /// The same column with each stored result converted, keeping its charge.
    pub fn map<U>(self, f: impl FnMut(T) -> U) -> Column<U> {
        match self {
            Column::Rows { vals, _charge } => Column::Rows {
                vals: vals.into_iter().map(f).collect(),
                _charge,
            },
            Column::Values(p) => Column::Values(PerValue {
                vals: p.vals.into_iter().map(f).collect(),
                slot: p.slot,
                _charge: p._charge,
            }),
        }
    }
}

impl<T: Send> Column<T> {
    /// Drop the column, freeing the stored results of a large one on the pool. Freeing
    /// the 102,000 decoded names of `order-by-full` on the query's thread took about 2 ms
    /// of its 13 ms on forge with 12 threads. The results go before the charge that
    /// holds them, as an ordinary drop orders them.
    pub fn drop_in_parallel(self) {
        let (vals, charge) = match self {
            Column::Rows { vals, _charge } => (vals, _charge),
            Column::Values(p) => (p.vals, p._charge),
        };
        if vals.len() > super::exec::PAR_THRESHOLD && std::mem::needs_drop::<T>() {
            vals.into_par_iter()
                .with_min_len(PAR_MIN_LEN)
                .for_each(drop);
        } else {
            drop(vals);
        }
        drop(charge);
    }
}

/// The distinct inputs of a column: a one-column table of sorted distinct ids (one row
/// for an expression without an input column) and each row's index into it.
struct Distinct {
    values: Table,
    slot: Option<Vec<u32>>,
}

/// Evaluate `exprs` (which must all be admissible together) once per distinct value of
/// their input: `eval` gets the table of distinct values and returns one result per
/// value. `None` when the expressions are not admitted (the caller evaluates the rows);
/// the outcome is recorded in `report` when the input was large enough to try.
///
/// `always` skips the reuse estimate (key tests over sorted distinct ids beat row-by-row
/// tests even when every value differs).
pub fn per_value<T: Send>(
    ctx: &Ctx,
    t: &Table,
    exprs: &[&Expr],
    always: bool,
    report: &mut Report,
    eval: impl FnOnce(&Table) -> Result<Vec<T>>,
) -> Result<Option<PerValue<T>>> {
    per_value_retained(ctx, t, exprs, always, report, |values, _, _| eval(values))
}

/// Evaluate a distinct column while admitting the heap payload of each result.
pub(super) fn per_value_retained<T: Send>(
    ctx: &Ctx,
    t: &Table,
    exprs: &[&Expr],
    always: bool,
    report: &mut Report,
    eval: impl FnOnce(&Table, &mut Option<RetainedCharge>, &mut u64) -> Result<Vec<T>>,
) -> Result<Option<PerValue<T>>> {
    let Some(d) = distinct(ctx, t, exprs, always, report)? else {
        return Ok(None);
    };
    let distinct_bytes = d.values.capacity_bytes();
    let size = std::mem::size_of::<T>() as u64;
    let mut retained = (d.slot.as_ref().map_or(0, Vec::capacity) as u64)
        .saturating_mul(4)
        .saturating_add(distinct_bytes)
        .saturating_add((d.values.len() as u64).saturating_mul(size));
    // Reuse is optional, so a charge that does not fit, before or after the evaluation,
    // leaves the rows to the caller instead of failing the query.
    let Ok(mut charge) = ctx.retained_charge(retained) else {
        return Ok(None);
    };
    let vals = eval(&d.values, &mut charge, &mut retained)?;
    debug_assert_eq!(vals.len(), d.values.len());
    drop(d.values);
    if let Some(charge) = &mut charge
        && charge
            .resize(retained - distinct_bytes + (vals.capacity() - vals.len()) as u64 * size)
            .is_err()
    {
        drop(vals);
        return Ok(None);
    }
    ctx.check()?;
    Ok(Some(PerValue {
        vals,
        slot: d.slot,
        _charge: charge,
    }))
}

/// Numeric ORDER keys can reuse fixed-width input IDs without retaining decoded
/// strings or populating the eager value cache. The reservation follows the returned
/// values and slots until the sort has finished.
///
/// An input of more than [`super::exec::PAR_THRESHOLD`] rows takes this path only when
/// its integers span a dense range, which [`cursor_integer_distinct`] reads in parallel,
/// and leaves other inputs to [`per_value`].
pub(super) fn cursor_numeric_values(
    ctx: &Ctx,
    t: &Table,
    e: &Expr,
    report: &mut Report,
    eval: impl FnOnce(
        &Table,
        &mut Option<RetainedCharge>,
        &mut u64,
    ) -> Result<Vec<Option<super::value::Value>>>,
) -> Result<Option<PerValue<Option<super::value::Value>>>> {
    fn numeric(e: &Expr) -> bool {
        match e {
            Expr::Var(_) => true,
            Expr::Const(id) => matches!(id.tag(), Tag::Int | Tag::Decimal | Tag::Double),
            Expr::Lit(_, value) => matches!(
                value,
                super::value::Value::Integer(_)
                    | super::value::Value::Decimal(_)
                    | super::value::Value::Float(_)
                    | super::value::Value::Double(_)
            ),
            Expr::Arith(a, b, _) => numeric(a) && numeric(b),
            Expr::Neg(e) | Expr::Pos(e) => numeric(e),
            Expr::Call(
                Func::Builtin(Function::Abs | Function::Floor | Function::Ceil | Function::Round),
                args,
            ) => args.iter().all(numeric),
            _ => false,
        }
    }
    if !ctx.opt.expr_cache || t.len() < MIN_ROWS || !numeric(e) {
        return Ok(None);
    }
    let Ok(Some(v)) = input(&[e]) else {
        return Ok(None);
    };
    let Some(column) = t.col_of(v) else {
        return Ok(None);
    };
    if !t.cols[column]
        .iter()
        .all(|id| matches!(id.tag(), Tag::Int | Tag::Decimal | Tag::Double | Tag::Undef))
    {
        return Ok(None);
    }
    let large = t.len() > super::exec::PAR_THRESHOLD;
    // A large input holds its slots and at most one position of each value in the range.
    let bytes = if large {
        (t.len() as u64 * 4).saturating_add(DENSE_SPAN as u64 * 64 + 4096)
    } else {
        (t.len() as u64).saturating_mul(256).saturating_add(4096)
    };
    let Ok(mut charge) = ctx.retained_charge(bytes) else {
        return Ok(None);
    };
    let d = match cursor_integer_distinct_scan(ctx, t, &[e], v, report)? {
        IntDistinct::Dense(d) => Some(d),
        IntDistinct::NonDense { .. } | IntDistinct::NotInt if large => None,
        IntDistinct::NonDense { runs } => {
            cursor_key_distinct_with_runs(ctx, t, &[e], v, false, runs, report)?
        }
        IntDistinct::NotInt => cursor_key_distinct_with_runs(ctx, t, &[e], v, false, None, report)?,
    };
    let Some(d) = d else {
        return Ok(None);
    };
    let distinct_bytes = d.values.capacity_bytes();
    let mut retained = d.values.len() as u64
        * std::mem::size_of::<Option<super::value::Value>>() as u64
        + d.slot.as_ref().map_or(0, |s| s.capacity() as u64 * 4)
        + 4096
        + distinct_bytes;
    if let Some(charge) = &mut charge {
        // Only the distinct table and its slots survive construction.
        if charge.resize(retained).is_err() {
            return Ok(None);
        }
    }
    // A numeric expression can widen even though its input is fixed-width.
    // Reserve a transient result before evaluation and charge every result
    // before the evaluator adds it to the retained column.
    let Ok(scratch) = (!matches!(e, Expr::Var(_)))
        .then(|| ctx.charge(super::bignum::AGG_SUM_PAYLOAD_BYTES))
        .transpose()
    else {
        return Ok(None);
    };
    let vals = eval(&d.values, &mut charge, &mut retained)?;
    ctx.check()?;
    drop((scratch, d.values));
    if let Some(charge) = &mut charge {
        let extra_slots = (vals.capacity() - vals.len()) as u64
            * std::mem::size_of::<Option<super::value::Value>>() as u64;
        charge.resize(retained - distinct_bytes + extra_slots)?;
    }
    Ok(Some(PerValue {
        vals,
        slot: d.slot,
        _charge: charge,
    }))
}

/// BIND reuse in both accounting modes: the value of `e` on every row, evaluated once per
/// distinct input value, or `None` when reuse is not admitted.
///
/// The input's size chooses the algorithm. A batch of at most
/// [`super::exec::PAR_THRESHOLD`] rows, which holds a cursor's batches, keeps only ids and
/// slots under a conservative reservation that covers the distinct set, the table, the
/// slots and the expanded output until the output is expanded, finds its distinct inputs
/// from a dense integer range or one sort, and expands on the calling thread. A larger
/// table estimates its distinct inputs before it collects them and expands in parallel.
/// Neither retains decoded heap values.
pub(super) fn column(
    ctx: &Ctx,
    t: &Table,
    e: &Expr,
    report: &mut Report,
    eval: impl FnOnce(&Table) -> Result<Vec<Id>>,
) -> Result<Option<Vec<Id>>> {
    // The size test comes first: `eligible` walks the expression and formats its
    // reason, which cost a one-row BIND, such as an aggregate's, about 400 instructions.
    if !ctx.opt.expr_cache || t.len() < MIN_ROWS {
        return Ok(None);
    }
    let Ok(v) = eligible(&[e]) else {
        return Ok(None);
    };
    if t.len() > super::exec::PAR_THRESHOLD {
        return Ok(per_value(ctx, t, &[e], false, report, eval)?.map(|p| p.rows(t.len())));
    }
    let bytes = (t.len() as u64).saturating_mul(128).saturating_add(1024);
    let Ok(_held) = ctx.charge(bytes) else {
        // Optional reuse may decline without consuming the remaining allowance.
        return Ok(None);
    };
    let d = match v {
        Some(v) => match cursor_integer_distinct_scan(ctx, t, &[e], v, report)? {
            IntDistinct::Dense(d) => Some(d),
            IntDistinct::NonDense { runs } => {
                cursor_key_distinct_with_runs(ctx, t, &[e], v, false, runs, report)?
            }
            IntDistinct::NotInt => {
                cursor_key_distinct_with_runs(ctx, t, &[e], v, false, None, report)?
            }
        },
        None => distinct(ctx, t, &[e], false, report)?,
    };
    let Some(d) = d else {
        return Ok(None);
    };
    let vals = eval(&d.values)?;
    debug_assert_eq!(vals.len(), d.values.len());
    ctx.check()?;
    // A batch is small enough that scheduling the expansion on Rayon costs more than
    // the id copies.
    let rows = match d.slot {
        Some(slot) => slot.iter().map(|&i| vals[i as usize]).collect(),
        None => vec![vals[0]; t.len()],
    };
    Ok(Some(rows))
}

/// Rows that one task of [`grouped_counts`] counts.
const COUNT_PIECE: usize = 1 << 16;

/// The bytes of an entry of [`Counts`] with its control byte.
const ENTRY: u64 = (size_of::<(Id, (u64, usize))>() + 1) as u64;

/// The rows of each input value of [`grouped_counts`] and the first row that has it.
type Counts = hashbrown::HashMap<Id, (u64, usize), rustc_hash::FxBuildHasher>;

/// The counts of some rows of [`grouped_counts`], with the charge of their table.
struct Tally<'c> {
    map: Counts,
    charge: Charge<'c>,
}

impl Tally<'_> {
    /// Count `rows` more rows of `id`, the first of them at row `first`, or `false` when
    /// a new id would make more than [`HASH_DISTINCT`] or the memory budget refuses the
    /// table's growth, which is admitted with the old table and the new one together.
    fn count(&mut self, id: Id, rows: u64, first: usize) -> bool {
        if let Some(e) = self.map.get_mut(&id) {
            e.0 += rows;
            e.1 = e.1.min(first);
            return true;
        }
        if self.map.len() >= HASH_DISTINCT {
            return false;
        }
        if self.map.len() == self.map.capacity() {
            let old = self.map.allocation_size() as u64;
            let grown = counts_bytes(self.map.capacity().saturating_add(1));
            if !self.charge.try_resize_optional(old.saturating_add(grown))
                || self.map.try_reserve(1).is_err()
                || !self
                    .charge
                    .try_resize_optional(self.map.allocation_size() as u64)
            {
                return false;
            }
        }
        self.map.insert(id, (rows, first));
        true
    }
}

/// The counts of two tasks of [`grouped_counts`] in one map: the smaller map folded into
/// the larger, which takes each id as [`Tally::count`] admits it. The larger map, with
/// the ids it took, when an id would make more than [`HASH_DISTINCT`] or the memory
/// budget refuses its growth.
fn merge_tallies<'c>(a: Tally<'c>, b: Tally<'c>) -> std::result::Result<Tally<'c>, Tally<'c>> {
    let (mut a, b) = if a.map.len() < b.map.len() {
        (b, a)
    } else {
        (a, b)
    };
    if b.map
        .into_iter()
        .all(|(id, (rows, first))| a.count(id, rows, first))
    {
        Ok(a)
    } else {
        Err(a)
    }
}

/// The most bytes a [`Counts`] that holds `target` entries allocates.
fn counts_bytes(target: usize) -> u64 {
    let buckets = if target < 4 {
        4usize
    } else if target < 8 {
        8
    } else {
        (target.saturating_mul(8) / 7).next_power_of_two()
    };
    (buckets as u64).saturating_mul(ENTRY).saturating_add(32)
}

/// One distinct result of a grouped expression: the result, the rows that give it and
/// the first of those rows.
pub(super) struct GroupCount {
    pub(super) key: Id,
    pub(super) rows: u64,
    pub(super) first: usize,
}

/// The groups of a GROUP BY on a BIND of `e` whose aggregates only count rows: each
/// distinct result of `e` over the rows of `t` with its rows, in order of the first row
/// that gives it. `e` is evaluated by `eval` once per distinct input value, as
/// [`column`] evaluates it, and the input values are counted instead of mapping every
/// row to its result, so no per-row result column or group lookup is formed. Errors
/// keep their meaning: a row whose result is an error leaves the BIND unbound, and those
/// rows count in the group of the unbound key.
///
/// `None` when `e` is not admitted, when its input column holds more than
/// [`HASH_DISTINCT`] distinct values (estimated first, then counted) or more than three
/// quarters as many distinct values as rows, as [`distinct`] declines them, or when the memory
/// budget declines the counting state. The caller then binds and groups every row, and
/// nothing has been recorded in `report`.
pub(super) fn grouped_counts(
    ctx: &Ctx,
    t: &Table,
    e: &Expr,
    report: &mut Report,
    eval: impl FnOnce(&Table) -> Result<Vec<Id>>,
) -> Result<Option<Vec<GroupCount>>> {
    let n = t.len();
    if !ctx.opt.expr_cache || n < MIN_ROWS {
        return Ok(None);
    }
    let Ok(Some(v)) = eligible(&[e]) else {
        return Ok(None);
    };
    let Some(c) = t.col_of(v) else {
        return Ok(None);
    };
    let col = &t.cols[c];
    let est = if t.sorted.first() == Some(&v) {
        1 + col.windows(2).filter(|w| w[0] != w[1]).count()
    } else {
        estimate_distinct(col)
    };
    if est > HASH_DISTINCT {
        return Ok(None);
    }
    // One map per task, merged pairwise. Each map admits its table's growth to the
    // memory budget before it grows, and takes no id past HASH_DISTINCT, so that a
    // refusal or too many ids leave the rows to be bound one by one.
    let tally = || {
        ctx.try_charge_optional(0).map(|charge| Tally {
            map: Counts::default(),
            charge,
        })
    };
    let counts = col
        .par_chunks(COUNT_PIECE)
        .enumerate()
        .map(|(p, piece)| -> Result<Option<Tally<'_>>> {
            ctx.check()?;
            let base = p * COUNT_PIECE;
            let Some(mut m) = tally() else {
                return Ok(None);
            };
            for (i, &id) in piece.iter().enumerate() {
                if !m.count(id, 1, base + i) {
                    return Ok(None);
                }
            }
            Ok(Some(m))
        })
        .try_reduce(tally, |a, b| {
            Ok(a.zip(b).and_then(|(a, b)| merge_tallies(a, b).ok()))
        })?;
    let Some(counts) = counts else {
        return Ok(None);
    };
    if counts.map.len() > n / 4 * 3 {
        return Ok(None);
    }
    // The values in order, their results, the groups of the results and the output,
    // each with at most one entry per value, admitted before they are formed.
    let distinct = counts.map.len() as u64;
    let rest = distinct.saturating_mul(
        (size_of::<(Id, (u64, usize))>() + 2 * size_of::<Id>() + size_of::<GroupCount>()) as u64
            + 2 * ENTRY,
    );
    if !counts
        .charge
        .try_resize_optional(counts.charge.bytes().saturating_add(rest))
    {
        return Ok(None);
    }
    let Tally {
        map: counts,
        charge: _held,
    } = counts;
    ctx.check()?;
    let mut inputs: Vec<(Id, (u64, usize))> = counts.into_iter().collect();
    inputs.sort_unstable_by_key(|&(id, _)| id);
    let mut values = Table::new(vec![v]);
    values.cols[0] = inputs.iter().map(|&(id, _)| id).collect();
    values.len = inputs.len();
    values.sorted = vec![v];
    let results = eval(&values)?;
    debug_assert_eq!(results.len(), inputs.len());
    ctx.check()?;
    report.push(ctx, &[e], n, Ok(inputs.len()));
    let mut groups: FxHashMap<Id, (u64, usize)> = FxHashMap::default();
    for (&key, &(_, (rows, first))) in results.iter().zip(&inputs) {
        let g = groups.entry(key).or_insert((0, first));
        g.0 += rows;
        g.1 = g.1.min(first);
    }
    let mut out: Vec<GroupCount> = groups
        .into_iter()
        .map(|(key, (rows, first))| GroupCount { key, rows, first })
        .collect();
    out.sort_unstable_by_key(|g| g.first);
    Ok(Some(out))
}

/// Whether the expressions are worth evaluating per value at all (pure, one input,
/// not trivial): `Ok(v)` with the input variable, else the reason.
pub fn eligible(exprs: &[&Expr]) -> std::result::Result<Option<VarId>, String> {
    let v = input(exprs)?;
    if !exprs.iter().any(|e| needs_values(e)) {
        return Err("reads no values".into());
    }
    if exprs.iter().all(|e| matches!(e, Expr::Var(_))) && v.is_some() {
        // a column copy is cheaper than the distinct pass, except where the value is
        // decoded (ORDER BY): the caller asks for those separately
        return Err("copies a column".into());
    }
    Ok(v)
}

fn distinct(
    ctx: &Ctx,
    t: &Table,
    exprs: &[&Expr],
    always: bool,
    report: &mut Report,
) -> Result<Option<Distinct>> {
    let n = t.len();
    if !ctx.opt.expr_cache || n < MIN_ROWS {
        return Ok(None);
    }
    let v = match input(exprs) {
        Ok(v) => v,
        Err(why) => {
            tracing::debug!(target: "sparkles::sparql::exprcache", "expression cache: {why}");
            return Ok(None);
        }
    };
    let Some(c) = v.and_then(|v| t.col_of(v)) else {
        // no input column: the same result on every row
        let values = match v {
            Some(v) => {
                let mut one = Table::new(vec![v]);
                one.push_row(&[Id::UNDEF]);
                one
            }
            None => Table::unit(),
        };
        report.push(ctx, exprs, n, Ok(1));
        return Ok(Some(Distinct { values, slot: None }));
    };
    let v = t.vars[c];
    let col = &t.cols[c];
    let runs = t.sorted.first() == Some(&v);
    let reject = |report: &mut Report, why: String| {
        tracing::debug!(target: "sparkles::sparql::exprcache", "expression cache: {why}");
        report.push(ctx, exprs, n, Err(why));
        Ok(None)
    };
    if u32::try_from(n).is_err() {
        return reject(report, "too many expression slots".into());
    }
    let est = if runs { 0 } else { estimate_distinct(col) };
    if !always && est > n / 2 {
        return reject(report, format!("about {est} distinct of {n} rows"));
    }
    // the slots, and a sorted copy of the column while it is deduplicated
    let Ok(_held) = ctx.charge((n * 12) as u64) else {
        return reject(report, "memory budget".into());
    };
    // few distinct values: collected by hashing, and each row looks up its slot
    let hashed = !runs && est <= HASH_DISTINCT;
    let mut uniq = if hashed {
        let set = col
            .par_chunks(1 << 16)
            .map(|c| c.iter().copied().collect::<FxHashSet<Id>>())
            .reduce(FxHashSet::default, |mut a, b| {
                a.extend(b);
                a
            });
        let mut u: Vec<Id> = set.into_iter().collect();
        u.sort_unstable();
        u
    } else {
        let mut u = col.clone();
        if !runs {
            u.par_sort_unstable();
        }
        u.dedup();
        u
    };
    uniq.shrink_to_fit();
    report.2 = Some((n, uniq.len()));
    if !always && uniq.len() > n / 4 * 3 {
        return reject(report, format!("{} distinct of {n} rows", uniq.len()));
    }
    ctx.check()?;
    let slot: Vec<u32> = if hashed {
        let at: FxHashMap<Id, u32> = uniq
            .iter()
            .enumerate()
            .map(|(j, id)| (*id, j as u32))
            .collect();
        col.par_iter()
            .with_min_len(PAR_MIN_LEN)
            .map(|id| at[id])
            .collect()
    } else if runs {
        // `uniq` lists the runs in column order
        let mut j = 0u32;
        col.iter()
            .enumerate()
            .map(|(i, id)| {
                if i > 0 && *id != col[i - 1] {
                    j += 1;
                }
                j
            })
            .collect()
    } else {
        col.par_iter()
            .with_min_len(PAR_MIN_LEN)
            .map(|id| uniq.binary_search(id).unwrap() as u32)
            .collect()
    };
    report.push(ctx, exprs, n, Ok(uniq.len()));
    let mut values = Table::new(vec![v]);
    values.len = uniq.len();
    values.cols[0] = uniq;
    values.sorted = vec![v];
    Ok(Some(Distinct {
        values,
        slot: Some(slot),
    }))
}

/// Estimated number of distinct ids in `col`: the runs of equal ids bound it exactly,
/// and a sample of one row per stratum estimates repeats anywhere (bias-corrected Chao1
/// from the values seen once and twice; a sample without any repeat is no evidence of
/// repeats).
fn estimate_distinct(col: &[Id]) -> usize {
    let n = col.len();
    let runs = 1 + col.windows(2).filter(|w| w[0] != w[1]).count();
    if runs <= n / 2 || n <= SAMPLE {
        if n <= SAMPLE {
            let mut seen: Vec<Id> = col.to_vec();
            seen.sort_unstable();
            seen.dedup();
            return seen.len();
        }
        return runs;
    }
    let mut counts: FxHashMap<Id, u32> = FxHashMap::default();
    counts.reserve(SAMPLE);
    for k in 0..SAMPLE {
        let (lo, hi) = (k * n / SAMPLE, (k + 1) * n / SAMPLE);
        let r = (k as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 11;
        let i = lo + (r % (hi - lo) as u64) as usize;
        *counts.entry(col[i]).or_default() += 1;
    }
    let d = counts.len();
    let f1 = counts.values().filter(|&&c| c == 1).count();
    let f2 = counts.values().filter(|&&c| c == 2).count();
    let est = if f1 == d {
        // every sampled value seen once: no evidence of repeats
        n
    } else {
        d + f1 * f1.saturating_sub(1) / (2 * (f2 + 1))
    };
    est.min(runs)
}

/// The FILTER conjuncts that run per distinct value: pure conjuncts over one variable,
/// grouped by it. Returns the mask of those groups and the conjuncts left for
/// row-by-row evaluation (on the rows that pass), or `None` when no group ran per value.
///
/// A batch of at most [`super::exec::PAR_THRESHOLD`] rows, which holds a cursor's
/// batches, whose conjuncts all read one variable runs them together under one
/// reservation (see [`batch_filter`]). Other inputs group their conjuncts by variable.
pub fn filter(
    ctx: &Ctx,
    t: &Table,
    exprs: &[Expr],
    report: &mut Report,
) -> Result<Option<(Vec<bool>, Vec<Expr>)>> {
    // Evaluating a direct ID comparison once per distinct input still requires
    // hashing or sorting every input. Leave these conjuncts to the ID kernel.
    fn by_id(ctx: &Ctx, e: &Expr) -> bool {
        match e {
            Expr::Not(a) => by_id(ctx, a),
            Expr::And(a, b) | Expr::Or(a, b) => by_id(ctx, a) && by_id(ctx, b),
            _ => super::expr::id_predicate(e, ctx),
        }
    }
    if !ctx.opt.expr_cache || t.len() < MIN_ROWS {
        return Ok(None);
    }
    if exprs.iter().all(|e| by_id(ctx, e)) {
        return Ok(None);
    }
    if t.len() <= super::exec::PAR_THRESHOLD && eligible(&exprs.iter().collect::<Vec<_>>()).is_ok()
    {
        return batch_filter(ctx, t, exprs, report);
    }
    let mut groups: Vec<(Option<VarId>, Vec<&Expr>)> = Vec::new();
    let mut rest: Vec<&Expr> = Vec::new();
    for e in exprs {
        match eligible(&[e]) {
            Ok(v) => match groups.iter_mut().find(|(g, _)| *g == v) {
                Some((_, es)) => es.push(e),
                None => groups.push((v, vec![e])),
            },
            Err(why) => {
                tracing::debug!(target: "sparkles::sparql::exprcache", "expression cache: {why}");
                rest.push(e);
            }
        }
    }
    let mut keep: Option<Vec<bool>> = None;
    for (v, es) in groups {
        let owned: Vec<Expr> = es.iter().map(|e| (*e).clone()).collect();
        let kf = v.and_then(|v| super::keyfilter::KeyFilter::new_for(ctx, &owned, v));
        let hit = per_value(ctx, t, &es, kf.is_some(), report, |values| match (&kf, v) {
            (Some(kf), Some(v)) => key_filter_mask(ctx, kf, &values.cols[0], v, &owned),
            _ => super::exec::filter_mask(ctx, values, &owned),
        })?;
        let Some(hit) = hit else {
            rest.extend(es);
            continue;
        };
        keep = Some(match keep {
            None => hit.rows(t.len()),
            Some(mut k) => {
                k.par_iter_mut()
                    .with_min_len(PAR_MIN_LEN)
                    .enumerate()
                    .for_each(|(i, k)| *k = *k && *hit.get(i));
                k
            }
        });
    }
    Ok(keep.map(|k| (k, rest.into_iter().cloned().collect())))
}

/// Batch-local FILTER reuse stores only ids, slots and booleans. A conservative
/// reservation covers distinct construction and key-test scratch until expansion, and no
/// decoded value outlives the batch.
#[inline(never)]
fn batch_filter(
    ctx: &Ctx,
    t: &Table,
    exprs: &[Expr],
    report: &mut Report,
) -> Result<Option<(Vec<bool>, Vec<Expr>)>> {
    let Ok(_refs) = ctx.charge((exprs.len() as u64).saturating_mul(8)) else {
        return Ok(None);
    };
    let refs: Vec<&Expr> = exprs.iter().collect();
    let Ok(v) = eligible(&refs) else {
        return Ok(None);
    };
    let key_bytes =
        v.and_then(|v| super::keyfilter::KeyFilter::cursor_scratch_bytes(exprs, v, t.len()));
    // A dense integer map holds at most half a batch of positions and
    // distinct IDs, plus one slot per input. The unsorted fallback also
    // holds the input IDs paired with their row numbers.
    let n = t.len() as u64;
    let dense = n * 14 + 1024;
    let Ok(_held) = ctx.charge(dense) else {
        return Ok(None);
    };
    let d = if let Some(v) = v {
        let scan = if key_bytes.is_none() {
            cursor_integer_distinct_scan(ctx, t, &refs, v, report)?
        } else {
            IntDistinct::NotInt
        };
        match scan {
            IntDistinct::Dense(d) => Some(d),
            other => {
                let runs = match (other, t.col_of(v)) {
                    (IntDistinct::NonDense { runs }, _) => runs,
                    (_, Some(c)) => non_decreasing_runs(ctx, &t.cols[c])?,
                    _ => None,
                };
                let pairs =
                    n * (size_of::<(Id, u32)>() + size_of::<Id>() + size_of::<u32>()) as u64;
                if runs.is_none() && _held.resize(pairs + 1024).is_err() {
                    return Ok(None);
                }
                cursor_key_distinct_with_runs(ctx, t, &refs, v, key_bytes.is_some(), runs, report)?
            }
        }
    } else {
        distinct(ctx, t, &refs, false, report)?
    };
    let Some(d) = d else {
        drop(_held);
        return if key_bytes.is_none() {
            if let Some(keep) = super::colfilter::try_filter_mask(ctx, t, exprs)? {
                return Ok(Some((keep, Vec::new())));
            }
            numeric_filter(ctx, t, exprs).map(|keep| keep.map(|keep| (keep, Vec::new())))
        } else {
            Ok(None)
        };
    };
    let retained = d.values.capacity_bytes()
        + d.slot
            .as_ref()
            .map_or(0, |slots| slots.capacity() as u64 * 4)
        + n
        + d.values.len() as u64
        + 1024;
    if _held
        .resize(retained.saturating_add(key_bytes.unwrap_or(0)))
        .is_err()
    {
        return Ok(None);
    }
    let vals = match (key_bytes, v) {
        // The shape admits key tests, but a pattern that does not compile or a charge
        // that does not fit leaves the values to the general evaluator, where an
        // invalid pattern is an error and so fails the filter.
        (Some(_), Some(v)) => match super::keyfilter::KeyFilter::new_for(ctx, exprs, v) {
            Some(kf) => key_filter_mask(ctx, &kf, &d.values.cols[0], v, exprs)?,
            None => super::exec::filter_mask(ctx, &d.values, exprs)?,
        },
        _ => super::exec::filter_mask(ctx, &d.values, exprs)?,
    };
    ctx.check()?;
    Ok(Some((
        PerValue {
            vals,
            slot: d.slot,
            _charge: None,
        }
        .rows(t.len()),
        Vec::new(),
    )))
}

/// Batch-local numeric dictionary evaluation after ordinary distinct reuse was
/// declined. An optional memory failure returns to scalar filtering, and no decoded
/// dictionary outlives the batch.
#[inline(never)]
fn numeric_filter(ctx: &Ctx, t: &Table, exprs: &[Expr]) -> Result<Option<Vec<bool>>> {
    fn numeric(e: &Expr) -> bool {
        match e {
            Expr::Var(_) => true,
            Expr::Const(id) => matches!(
                id.tag(),
                crate::id::Tag::Int | crate::id::Tag::Decimal | crate::id::Tag::Double
            ),
            Expr::Lit(_, value) => matches!(
                value,
                super::value::Value::Integer(_)
                    | super::value::Value::Decimal(_)
                    | super::value::Value::Float(_)
                    | super::value::Value::Double(_)
            ),
            Expr::Arith(a, b, _)
            | Expr::Cmp(a, b, _)
            | Expr::Eq(a, b)
            | Expr::And(a, b)
            | Expr::Or(a, b) => numeric(a) && numeric(b),
            Expr::Neg(e) | Expr::Pos(e) | Expr::Not(e) => numeric(e),
            Expr::Call(
                super::expr::Func::Builtin(
                    spargebra::algebra::Function::Abs
                    | spargebra::algebra::Function::Floor
                    | spargebra::algebra::Function::Ceil
                    | spargebra::algebra::Function::Round,
                ),
                args,
            ) => args.iter().all(numeric),
            _ => false,
        }
    }
    if !ctx.opt.expr_cache || t.len() < 4096 || !exprs.iter().all(numeric) {
        return Ok(None);
    }
    let bytes = t.len() as u64 * (std::mem::size_of::<Option<super::value::Value>>() as u64 + 2)
        + ctx.nvars() as u64 * 16
        + exprs.len() as u64 * 8
        + t.width() as u64 * std::mem::size_of::<Option<Vec<Option<super::value::Value>>>>() as u64
        + 4096;
    let Ok(_charge) = ctx.retained_charge(bytes) else {
        return Ok(None);
    };
    let Ok(Some(var)) = eligible(&exprs.iter().collect::<Vec<_>>()) else {
        return Ok(None);
    };
    let Some(column) = t.col_of(var) else {
        return Ok(None);
    };
    let values = match dictionary_values(ctx, t, &Expr::Var(var)) {
        Ok(Some(values)) => values,
        Ok(None) => return Ok(None),
        Err(crate::Error::BudgetExceeded(b))
            if matches!(
                b.kind,
                crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if values.vals.iter().flatten().any(|v| {
        !matches!(
            v,
            super::value::Value::Integer(_)
                | super::value::Value::Decimal(_)
                | super::value::Value::Float(_)
                | super::value::Value::Double(_)
                | super::value::Value::Bool(_)
        )
    }) {
        return Ok(None);
    }
    let mut decoded = Vec::with_capacity(t.len());
    for row in 0..t.len() {
        if row.is_multiple_of(1024) {
            ctx.check()?;
        }
        decoded.push(values.get(row).clone());
    }
    let mut cols = vec![None; t.width()];
    cols[column] = Some(decoded);
    let map = t.var_map(ctx.nvars());
    let keep = super::exec::map_rows(
        ctx,
        t.len(),
        t.len() > super::exec::PAR_THRESHOLD && exprs.iter().all(Expr::parallel),
        |i| {
            let row = super::expr::Row {
                table: t,
                i,
                map: &map,
                dec: Some(&cols),
                exists: None,
            };
            exprs
                .iter()
                .all(|e| super::expr::ebv(e, &row, ctx).unwrap_or(false))
        },
    )?;
    ctx.check()?;
    Ok(Some(keep))
}

/// The widest range of integers that [`cursor_integer_distinct`] maps directly.
const DENSE_SPAN: usize = 1 << 16;

/// Accumulate the observed range only while every key is an inline integer.
#[inline]
pub(super) fn integer_range((lo, hi): (u64, u64), id: &Id) -> Option<(u64, u64)> {
    (id.tag() == Tag::Int).then(|| (lo.min(id.payload()), hi.max(id.payload())))
}

pub(super) fn dense_span(lo: u64, hi: u64, rows: usize) -> Option<usize> {
    let span = hi.checked_sub(lo)?.checked_add(1)?;
    (span <= (rows / 2).min(DENSE_SPAN) as u64).then_some(span as usize)
}

/// A full ID subtraction includes the tag. An outlier or a different
/// tag cannot hit a slot just because its payload lies in range.
#[inline]
pub(super) fn dense_offset(id: Id, base: u64, len: usize) -> Option<usize> {
    let offset = id.0.wrapping_sub(base);
    (offset < len as u64).then_some(offset as usize)
}
/// The rows above which [`cursor_integer_distinct`] maps in parallel. Mapping takes about
/// a nanosecond a row, which a cursor's batches of a few tens of thousands of rows do not
/// amortize on the pool.
const DENSE_PAR_ROWS: usize = 1 << 18;

/// Outcome of [`cursor_integer_distinct_scan`]: either a dense integer mapping, a
/// non-dense all-integer batch (with its exact run count when monotonically
/// non-decreasing in [`Id`] order), or a column containing another term tag.
enum IntDistinct {
    Dense(Distinct),
    NonDense { runs: Option<usize> },
    NotInt,
}

#[cfg(test)]
fn cursor_integer_distinct(
    ctx: &Ctx,
    t: &Table,
    exprs: &[&Expr],
    v: VarId,
    report: &mut Report,
) -> Result<Option<Distinct>> {
    match cursor_integer_distinct_scan(ctx, t, exprs, v, report)? {
        IntDistinct::Dense(d) => Ok(Some(d)),
        IntDistinct::NonDense { .. } | IntDistinct::NotInt => Ok(None),
    }
}

fn cursor_integer_distinct_scan(
    ctx: &Ctx,
    t: &Table,
    exprs: &[&Expr],
    v: VarId,
    report: &mut Report,
) -> Result<IntDistinct> {
    let Some(column) = t.col_of(v) else {
        return Ok(IntDistinct::NotInt);
    };
    if t.len() > DENSE_PAR_ROWS {
        return Ok(
            match par_integer_distinct(ctx, t, exprs, v, column, report)? {
                Some(d) => IntDistinct::Dense(d),
                None => IntDistinct::NotInt,
            },
        );
    }
    let col = &t.cols[column];
    let Some(&first) = col.first() else {
        return Ok(IntDistinct::NotInt);
    };
    let mut lo = first;
    let mut hi = first;
    let mut prev = first;
    let mut non_decreasing = true;
    let mut runs = 1usize;
    for chunk in col.chunks(1024) {
        ctx.check()?;
        for &id in chunk {
            lo = lo.min(id);
            hi = hi.max(id);
            non_decreasing &= id >= prev;
            runs += usize::from(id != prev);
            prev = id;
        }
        // The tag occupies the high bits. Both extrema have the integer
        // tag exactly when every ID seen so far is an inline integer.
        if lo.tag() != Tag::Int || hi.tag() != Tag::Int {
            return Ok(IntDistinct::NotInt);
        }
    }
    let (lo, hi) = (lo.payload(), hi.payload());
    let Some(span) = dense_span(lo, hi, t.len()) else {
        return Ok(IntDistinct::NonDense {
            runs: non_decreasing.then_some(runs),
        });
    };
    let mut positions = vec![u32::MAX; span];
    for chunk in col.chunks(1024) {
        ctx.check()?;
        for &id in chunk {
            positions[(id.payload() - lo) as usize] = 0;
        }
    }
    let mut values = Table::new(vec![v]);
    for (offset, slot) in positions.iter_mut().enumerate() {
        if offset.is_multiple_of(1024) {
            ctx.check()?;
        }
        if *slot != u32::MAX {
            *slot = values.len as u32;
            values.push_row(&[Id::new(Tag::Int, lo + offset as u64)]);
        }
    }
    // Evaluate only observed IDs, never hypothetical holes in the integer range.
    // Direct slot lookup avoids hashing or sorting thousands of repeated numerals.
    let mut slot = Vec::with_capacity(t.len());
    for chunk in col.chunks(1024) {
        ctx.check()?;
        for &id in chunk {
            slot.push(positions[(id.payload() - lo) as usize]);
        }
    }
    values.sorted = vec![v];
    report.push(ctx, exprs, t.len(), Ok(values.len));
    Ok(IntDistinct::Dense(Distinct {
        values,
        slot: Some(slot),
    }))
}

/// [`cursor_integer_distinct`] for an input of more than [`super::exec::PAR_THRESHOLD`]
/// rows, whose range, observed values and slots are found in parallel pieces.
fn par_integer_distinct(
    ctx: &Ctx,
    t: &Table,
    exprs: &[&Expr],
    v: VarId,
    column: usize,
    report: &mut Report,
) -> Result<Option<Distinct>> {
    const PIECE: usize = 1 << 16;
    let col = &t.cols[column];
    ctx.check()?;
    let range = col
        .par_chunks(PIECE)
        .map(|piece| piece.iter().try_fold((u64::MAX, 0), integer_range))
        .try_reduce(|| (u64::MAX, 0), |a, b| Some((a.0.min(b.0), a.1.max(b.1))));
    let Some((lo, hi)) = range else {
        return Ok(None);
    };
    let Some(span) = dense_span(lo, hi, t.len()) else {
        return Ok(None);
    };
    ctx.check()?;
    let seen = col
        .par_chunks(PIECE)
        .map(|piece| {
            let mut seen = vec![false; span];
            for id in piece {
                seen[(id.payload() - lo) as usize] = true;
            }
            seen
        })
        .reduce(
            || vec![false; span],
            |mut a, b| {
                a.iter_mut().zip(b).for_each(|(a, b)| *a |= b);
                a
            },
        );
    ctx.check()?;
    let mut values = Table::new(vec![v]);
    let mut positions = vec![u32::MAX; span];
    for (offset, seen) in seen.into_iter().enumerate() {
        if seen {
            positions[offset] = values.len as u32;
            values.push_row(&[Id::new(Tag::Int, lo + offset as u64)]);
        }
    }
    let slot: Vec<u32> = col
        .par_iter()
        .with_min_len(super::exec::PAR_MIN_LEN)
        .map(|id| positions[(id.payload() - lo) as usize])
        .collect();
    ctx.check()?;
    values.sorted = vec![v];
    report.push(ctx, exprs, t.len(), Ok(values.len));
    Ok(Some(Distinct {
        values,
        slot: Some(slot),
    }))
}

#[cfg(test)]
fn cursor_key_distinct(
    ctx: &Ctx,
    t: &Table,
    exprs: &[&Expr],
    v: VarId,
    always: bool,
    report: &mut Report,
) -> Result<Option<Distinct>> {
    cursor_key_distinct_with_runs(ctx, t, exprs, v, always, None, report)
}

fn non_decreasing_runs(ctx: &Ctx, col: &[Id]) -> Result<Option<usize>> {
    let Some(&first) = col.first() else {
        return Ok(Some(0));
    };
    let mut prev = first;
    let mut runs = 1usize;
    for chunk in col.chunks(1024) {
        ctx.check()?;
        for &id in chunk {
            if id < prev {
                return Ok(None);
            }
            if id != prev {
                runs += 1;
                prev = id;
            }
        }
    }
    Ok(Some(runs))
}

fn cursor_key_distinct_with_runs(
    ctx: &Ctx,
    t: &Table,
    exprs: &[&Expr],
    v: VarId,
    always: bool,
    known_runs: Option<usize>,
    report: &mut Report,
) -> Result<Option<Distinct>> {
    let Some(c) = t.col_of(v) else {
        return distinct(ctx, t, exprs, always, report);
    };
    let n = t.len();
    if n > u32::MAX as usize {
        report.push(ctx, exprs, n, Err("too many row positions".into()));
        return Ok(None);
    }
    let col = &t.cols[c];
    // A column that is already non-decreasing in Id order (whether marked sorted on `v`
    // or monotone by index order, e.g. PSO scan order on correlated values) needs neither
    // a pair buffer nor a sort to count its distinct keys or build its slots.
    let sorted_runs = match known_runs {
        Some(runs) => Some(runs),
        None => non_decreasing_runs(ctx, col)?,
    };
    if let Some(runs) = sorted_runs {
        report.2 = Some((n, runs));
        if !always && runs > n / 4 * 3 {
            report.push(ctx, exprs, n, Err(format!("{runs} distinct of {n} rows")));
            return Ok(None);
        }
        let mut uniq = Vec::with_capacity(runs);
        let mut slot = Vec::with_capacity(n);
        if let Some(&first) = col.first() {
            let mut prev = first;
            uniq.push(prev);
            let mut cur = 0u32;
            for chunk in col.chunks(1024) {
                ctx.check()?;
                for &id in chunk {
                    if id != prev {
                        prev = id;
                        uniq.push(id);
                        cur += 1;
                    }
                    slot.push(cur);
                }
            }
        }
        ctx.check()?;
        report.push(ctx, exprs, n, Ok(uniq.len()));
        let mut values = Table::new(vec![v]);
        values.len = uniq.len();
        values.cols[0] = uniq;
        values.sorted = vec![v];
        return Ok(Some(Distinct {
            values,
            slot: Some(slot),
        }));
    }
    // Key tests admit unique inputs too: sort IDs with row positions once,
    // avoiding a reuse estimate and two temporary hash tables.
    let mut pairs: Vec<(Id, u32)> = col
        .iter()
        .enumerate()
        .map(|(i, id)| (*id, i as u32))
        .collect();
    if n < 16_384 {
        pairs.sort_unstable_by_key(|p| p.0);
    } else {
        pairs.par_sort_unstable_by_key(|p| p.0);
    }
    let mut distinct_count = 0usize;
    if let Some(&(first, _)) = pairs.first() {
        distinct_count = 1;
        let mut prev = first;
        for chunk in pairs.chunks(4096) {
            ctx.check()?;
            for &(id, _) in chunk {
                if id != prev {
                    distinct_count += 1;
                    prev = id;
                }
            }
        }
    }
    ctx.check()?;
    report.2 = Some((n, distinct_count));
    if !always && distinct_count > n / 4 * 3 {
        report.push(
            ctx,
            exprs,
            n,
            Err(format!("{distinct_count} distinct of {n} rows")),
        );
        return Ok(None);
    }
    let mut uniq = Vec::with_capacity(distinct_count);
    let mut slot = vec![0; n];
    for (at, (id, row)) in pairs.into_iter().enumerate() {
        if at.is_multiple_of(1024) {
            ctx.check()?;
        }
        if uniq.last() != Some(&id) {
            uniq.push(id);
        }
        slot[row as usize] = (uniq.len() - 1) as u32;
    }
    ctx.check()?;
    report.push(ctx, exprs, n, Ok(uniq.len()));
    let mut values = Table::new(vec![v]);
    values.len = uniq.len();
    values.cols[0] = uniq;
    values.sorted = vec![v];
    Ok(Some(Distinct {
        values,
        slot: Some(slot),
    }))
}

/// Outcome of FILTER conjuncts over `v` (and no other variable) for each of the sorted
/// distinct ids `uniq`, an error failing the filter; also whether they were tested on
/// vocabulary keys.
pub(super) fn filter_values(
    ctx: &Ctx,
    uniq: &[Id],
    v: VarId,
    exprs: &[Expr],
) -> Result<(Vec<bool>, bool)> {
    if let Some(kf) = super::keyfilter::KeyFilter::new_for(ctx, exprs, v) {
        return Ok((key_filter_mask(ctx, &kf, uniq, v, exprs)?, true));
    }
    // The caller still owns the sorted runs. The evaluator's table holds
    // a second column for the duration of filter_mask, including on error.
    let _column = ctx.charge(std::mem::size_of_val(uniq) as u64)?;
    let mut values = Table::new(vec![v]);
    values.len = uniq.len();
    values.cols[0] = uniq.to_vec();
    values.sorted = vec![v];
    Ok((super::exec::filter_mask(ctx, &values, exprs)?, false))
}

/// Outcome of a key filter for sorted distinct ids: base-vocabulary terms are tested on
/// their keys straight from the front-coded blocks (in parallel, each block visited once),
/// update-added terms on their delta keys, and everything else (inline literals, blank
/// nodes, unbound) by the general evaluator.
pub(super) fn key_filter_mask(
    ctx: &Ctx,
    kf: &super::keyfilter::KeyFilter,
    uniq: &[Id],
    v: VarId,
    exprs: &[Expr],
) -> Result<Vec<bool>> {
    let vocab = &ctx.snap.generation.vocab;
    let mut hit = vec![false; uniq.len()];
    // raw ids sort by tag first, so the vocabulary ids are one contiguous range
    let lo = uniq.partition_point(|id| id.tag() < Tag::Vocab);
    let hi = lo + uniq[lo..].partition_point(|id| id.tag() == Tag::Vocab);
    ctx.check()?;
    // the vocabulary ids whose keys are read: with a fixed start, only those of the keys
    // with that start (the vocabulary is sorted by key); otherwise narrowed by term kind
    // (skipping IRIs for literal-only filters and triple terms for all key filters)
    let spans: Vec<(usize, usize)> = kf
        .vocab_spans(vocab)
        .into_iter()
        .map(|(a, b)| {
            let at = |x: u64| lo + uniq[lo..hi].partition_point(|id| vocab.rank_or_end(*id).0 < x);
            (at(a), at(b))
        })
        .filter(|(s, e)| s < e)
        .collect();
    let block_pf = kf.block_prefilter(vocab);
    // a copy of the filter per task: threads sharing a regular expression contend for
    // its match caches
    let mut read: Vec<(&mut [bool], &[Id])> = Vec::with_capacity(spans.len());
    let mut rest_hit = &mut hit[..];
    let mut at = 0;
    for &(s, e) in &spans {
        let (_, tail) = rest_hit.split_at_mut(s - at);
        let (span, tail) = tail.split_at_mut(e - s);
        read.push((span, &uniq[s..e]));
        rest_hit = tail;
        at = e;
    }
    if uniq.len() <= 4096 {
        // A few thousand values, such as those of a cursor's batch, do not amortize
        // scheduling tasks on Rayon.
        let bound = kf.bind();
        for (h, ids) in read {
            let _payload_charge = ctx.charge(ids.len() as u64 * 8 + 64)?;
            let payloads: Vec<u64> = ids.iter().map(|id| vocab.rank_or_end(*id).0).collect();
            bound.test_vocab_payloads(ctx, vocab, &payloads, block_pf, h)?;
        }
    } else {
        read.into_par_iter()
            .flat_map(|(h, ids)| h.par_chunks_mut(4096).zip(ids.par_chunks(4096)))
            .try_for_each_init(
                || kf.clone(),
                |kf, (h, ids)| {
                    let payloads: Vec<u64> =
                        ids.iter().map(|id| vocab.rank_or_end(*id).0).collect();
                    let bound = kf.bind();
                    bound.test_vocab_payloads(ctx, vocab, &payloads, block_pf, h)
                },
            )?;
    }
    let mut rest = Table::new(vec![v]);
    let mut rest_at = Vec::new();
    let bound_other = (lo > 0 || hi < uniq.len()).then(|| kf.bind());
    for (i, id) in uniq.iter().enumerate().filter(|(i, _)| *i < lo || *i >= hi) {
        if i.is_multiple_of(1024) {
            ctx.check()?;
        }
        // Terms added by updates and query-local terms are tested on their keys without
        // copying them, and the rest by the general evaluator.
        let bound = bound_other.as_ref().expect("non-vocab id exists");
        let test = match id.tag() {
            Tag::Delta => ctx
                .snap
                .generation
                .dvocab
                .with(|vocab| vocab.get(id.payload()).map(|key| bound.test(key))),
            Tag::Local => ctx.with_local_key(id.payload(), |key| bound.test(key)),
            _ => None,
        };
        match test {
            Some(test) => hit[i] = test,
            None => {
                rest.push_row(&[*id]);
                rest_at.push(i);
            }
        }
    }
    if !rest_at.is_empty() {
        for (i, h) in rest_at
            .into_iter()
            .zip(super::exec::filter_mask(ctx, &rest, exprs)?)
        {
            hit[i] = h;
        }
    }
    Ok(hit)
}

/// Which ids of a column [`sorted_values`] decodes, and how it treats the switches and
/// refusals of its callers.
#[derive(Clone, Copy)]
struct SortedDecode {
    /// the ids decoded, the others keeping the unbound sentinel in slot 0
    ids: DecodeIds,
    /// Whether the decoding is the value reuse that `expr_cache` switches and that
    /// needs [`MIN_ROWS`] rows. The row-aligned pre-decode of [`super::exec`] is not.
    reuse: bool,
    /// Large inputs can always fall back to per-value reuse. A variable
    /// ORDER key with base vocabulary terms can also fall back to rows
    /// if either payload storage or transient decoding runs out of room.
    decline: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DecodeIds {
    /// every row's id, inline numbers included
    Every,
    /// the ids of the base vocabulary, the delta vocabulary and the query's local terms
    Dictionary,
    /// the ids of the base vocabulary
    Vocab,
}

impl DecodeIds {
    #[inline]
    fn decodes(self, id: Id) -> bool {
        match self {
            DecodeIds::Every => true,
            DecodeIds::Dictionary => matches!(id.tag(), Tag::Vocab | Tag::Delta | Tag::Local),
            DecodeIds::Vocab => id.tag() == Tag::Vocab,
        }
    }
}

/// Charge-owning ORDER variable values, decoded once per sorted ID. Unlike the
/// scalar cache, this operation-local bulk decoder never populates Ctx.values.
pub(super) fn cursor_variable_values(
    ctx: &Ctx,
    table: &Table,
    expr: &Expr,
) -> Result<Option<PerValue<Option<super::value::Value>>>> {
    let Expr::Var(var) = expr else {
        return Ok(None);
    };
    let decode = SortedDecode {
        ids: DecodeIds::Every,
        reuse: true,
        decline: table.len > super::exec::PAR_THRESHOLD,
    };
    sorted_values(ctx, table, *var, decode)
}

/// Decode only dictionary-backed values. Inline numeric IDs keep their cheap
/// direct path; their slots are the unbound sentinel and must not be read.
pub(super) fn dictionary_values(
    ctx: &Ctx,
    table: &Table,
    expr: &Expr,
) -> Result<Option<PerValue<Option<super::value::Value>>>> {
    let Expr::Var(var) = expr else {
        return Ok(None);
    };
    let decode = SortedDecode {
        ids: DecodeIds::Dictionary,
        reuse: true,
        decline: table.len > super::exec::PAR_THRESHOLD,
    };
    sorted_values(ctx, table, *var, decode)
}

/// The values of the base-vocabulary ids of `var`'s column, decoded once per distinct
/// id in key order, for the row-aligned pre-decode of [`super::exec`]. It runs whatever
/// the `expr_cache` switch says, and a refused payload declines it, since its caller
/// leaves the column to the rows. Every other id's slot is the unbound sentinel.
pub(super) fn vocabulary_values(
    ctx: &Ctx,
    table: &Table,
    var: VarId,
) -> Result<Option<PerValue<Option<super::value::Value>>>> {
    let decode = SortedDecode {
        ids: DecodeIds::Vocab,
        reuse: false,
        decline: true,
    };
    sorted_values(ctx, table, var, decode)
}

/// A scattered mapped read builds a block list before reconstructing keys.
/// The list is gone by the first key allocation, so the two use one charge.
/// Allow for both allocations while a key buffer grows.
fn decode_sorted_keys(
    ctx: &Ctx,
    ids: &[u64],
    visit: impl FnMut(u64, &[u8]) -> Result<()>,
) -> Result<()> {
    let scratch = ctx.charge(0)?;
    // Skip optional hints when their admission could refuse an otherwise
    // affordable decode. The callback still checks the actual allocation.
    let ahead =
        ctx.memory_room() >= (ids.len() as u64).saturating_mul(2 * size_of::<usize>() as u64);
    ctx.snap.generation.vocab.get_sorted_owned_with_ahead(
        ids,
        |need| {
            ctx.check()?;
            scratch.resize((need as u64).saturating_mul(2))
        },
        visit,
        ahead,
    )
}

/// Bytes left in a decoded key after its temporary parse storage is gone.
fn value_payload(value: &super::value::Value) -> u64 {
    use super::value::Value;
    match value {
        Value::BigInteger(n) => n.heap_bytes() + 32,
        Value::BigDecimal(n) => n.heap_bytes() + 32,
        Value::Triple(t) => {
            let subject = match &t.subject {
                oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str(),
                oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str(),
            };
            // The outer triple lives in an Arc. Only nested triples keep boxes.
            (2 * size_of::<usize>()
                + size_of::<oxrdf::Triple>()
                + subject.len()
                + t.predicate.as_str().len()
                + crate::access::preparation::term_heap_bytes(&t.object)) as u64
        }
        _ => value.text_heap_bytes().unwrap_or(0),
    }
}

/// The one sorted pre-decode of a column: its distinct ids sorted, each base-vocabulary
/// term decoded once in key order with its storage admitted before it is built, and a
/// slot per row. Its callers differ only in the parameters of [`SortedDecode`].
fn sorted_values(
    ctx: &Ctx,
    table: &Table,
    var: VarId,
    decode: SortedDecode,
) -> Result<Option<PerValue<Option<super::value::Value>>>> {
    if decode.reuse && (!ctx.opt.expr_cache || table.len < MIN_ROWS) {
        return Ok(None);
    }
    let Some(column) = table.col_of(var) else {
        return Ok(None);
    };
    if table.len > u32::MAX as usize {
        return Ok(None);
    }
    let ids = &table.cols[column];
    let dictionary_only = decode.ids != DecodeIds::Every;
    let dictionary = |id: Id| decode.ids.decodes(id);
    let count = if dictionary_only {
        ids.iter().filter(|&&id| dictionary(id)).count()
    } else {
        table.len
    };
    if dictionary_only && count < 256 {
        return Ok(None);
    }
    if !dictionary_only
        && ids.iter().all(|id| {
            matches!(
                id.tag(),
                Tag::Undef | Tag::Special | Tag::Int | Tag::Double | Tag::Decimal | Tag::Bool
            )
        })
    {
        // A large inline column keeps a value per row here, where per-value reuse keeps one
        // per distinct value.
        if table.len > super::exec::PAR_THRESHOLD {
            return Ok(None);
        }
        let bytes = table.len as u64
            * (std::mem::size_of::<Option<super::value::Value>>() as u64 * 2 + 8)
            + 4096;
        let Ok(charge) = ctx.retained_charge(bytes) else {
            return Ok(None);
        };
        let vals = ids
            .par_chunks(4096)
            .map(|chunk| {
                ctx.check()?;
                Ok(chunk.iter().map(|&id| ctx.value(id)).collect::<Vec<_>>())
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        ctx.check()?;
        return Ok(Some(PerValue {
            vals,
            slot: Some((0..table.len as u32).collect()),
            _charge: charge,
        }));
    }
    // The sorting pairs coexist with IDs and slots, then go before
    // allocating any values. Size the latter from the distinct count.
    let base = (count * size_of::<(Id, u32)>()
        + (count + 1) * size_of::<Id>()
        + table.len * size_of::<u32>()) as u64
        + 4096;
    let Ok(mut charge) = ctx.retained_charge(base) else {
        return Ok(None);
    };
    let mut pairs = Vec::with_capacity(count);
    pairs.extend(
        ids.iter()
            .copied()
            .enumerate()
            .filter(|&(_, id)| !dictionary_only || dictionary(id))
            .map(|(row, id)| (id, row as u32)),
    );
    if pairs.len() >= 16_384 {
        pairs.par_sort_unstable();
    } else {
        pairs.sort_unstable();
    }
    ctx.check()?;
    let mut unique = Vec::with_capacity(count + usize::from(dictionary_only));
    if dictionary_only {
        unique.push(Id::UNDEF);
    }
    let mut slots = vec![0u32; table.len];
    for (row, &(id, position)) in pairs.iter().enumerate() {
        if row.is_multiple_of(1024) {
            ctx.check()?;
        }
        if unique.last() != Some(&id) {
            unique.push(id);
        }
        slots[position as usize] = (unique.len() - 1) as u32;
    }
    drop(pairs);
    let lo = unique.partition_point(|id| id.tag() < Tag::Vocab);
    let hi = lo + unique[lo..].partition_point(|id| id.tag() == Tag::Vocab);
    let base = (unique.capacity() * size_of::<Id>()
        + slots.capacity() * size_of::<u32>()
        + unique.len() * size_of::<Option<super::value::Value>>()
        + (hi - lo) * size_of::<u64>()) as u64
        + 4096;
    if let Some(charge) = &mut charge
        && let Err(e) = charge.resize(base)
    {
        if super::ctx::is_memory_refusal(&e) {
            return Ok(None);
        }
        return Err(e);
    }
    let mut vals = vec![None; unique.len()];
    let mut payloads = unique[lo..hi]
        .iter()
        .map(|id| ctx.snap.generation.vocab.rank_or_end(*id).0)
        .collect::<Vec<_>>();
    let numeric = ctx
        .snap
        .generation
        .vocab
        .numeric()
        .filter(|num| payloads.iter().any(|&id| num.may_hold(id)));
    // The keys of the ids outside the numeric column's segments are asked for before the
    // column is read, so that a cold vocabulary reads them meanwhile. The hint is
    // optional, and a budget that does not hold its ids skips it.
    if let Some(num) = numeric
        && crate::index::io_hints()
        && (2..=1 << 16).contains(&payloads.len())
        && payloads.iter().any(|&p| num.may_hold(p))
    {
        let count = payloads.iter().filter(|&&p| !num.may_hold(p)).count();
        if let Ok(hint) = ctx.charge(count as u64 * 8) {
            let keys: Vec<u64> = payloads
                .iter()
                .copied()
                .filter(|&p| !num.may_hold(p))
                .collect();
            let _ = ctx
                .snap
                .generation
                .vocab
                .prefetch_sorted_checked(&keys, |need| hint.add(need as u64));
        }
    }
    let mut bytes = base;
    let mut retained_base = base;
    let step = ctx.reservation_step();
    // A numeric lookup holds its located entries and result, then its
    // result and two miss lists. Pieces without a numeric column borrow IDs.
    let lookup = if numeric.is_some() {
        payloads.len() as u64
            * (size_of::<(u8, u64)>() + size_of::<crate::vocab::numeric::Numeric>()) as u64
    } else {
        0
    };
    let parallel_bytes = lookup + payloads.len().div_ceil(DECODE_PIECE) as u64 * 256;
    let parallel = (payloads.len() > DECODE_PIECE)
        .then(|| ctx.charge(parallel_bytes).ok())
        .flatten();
    if let Some(_parallel) = parallel {
        match decode_in_pieces(ctx, &payloads, &mut vals[lo..hi], numeric, &mut charge)? {
            Some(payload) => bytes = bytes.saturating_add(payload),
            None => return Ok(None),
        }
    } else {
        if let Some(charge) = &mut charge
            && let Err(e) = charge.resize(base + lookup)
        {
            if super::ctx::is_memory_refusal(&e) {
                return Ok(None);
            }
            return Err(e);
        }
        let positions = if let Some(num) = numeric
            && !payloads.is_empty()
        {
            let found = num.get_many(&payloads);
            ctx.check()?;
            let mut positions = Vec::with_capacity(payloads.len());
            for (i, n) in found.into_iter().enumerate() {
                if let Some(value) = n.value() {
                    vals[lo + i] = Some(value);
                } else {
                    // Compact the misses in place, keeping their key order.
                    payloads[positions.len()] = payloads[i];
                    positions.push(lo + i);
                }
            }
            payloads.truncate(positions.len());
            Some(positions)
        } else {
            None
        };
        retained_base = base
            + positions
                .as_ref()
                .map_or(0, |p| (p.capacity() * size_of::<usize>()) as u64);
        if let Some(charge) = &mut charge {
            charge.resize(retained_base)?;
        }
        bytes = retained_base;
        let mut at = 0usize;
        let decoded = decode_sorted_keys(ctx, &payloads, |_, key| {
            if at.is_multiple_of(1024) {
                ctx.check()?;
            }
            // The decode bound covers temporary storage for this
            // key only. Carry its owned text into the next iteration.
            let bound = ctx.value_key_decode_bytes(key)?;
            if let Some(charge) = &mut charge {
                charge.cover(bytes.saturating_add(bound), step)?;
            }
            let pos = positions.as_ref().map_or(lo + at, |p| p[at]);
            let value = super::ctx::decode_value_key(key);
            let kept = value_payload(&value);
            bytes = bytes.saturating_add(kept);
            vals[pos] = Some(value);
            at += 1;
            Ok::<_, crate::error::Error>(())
        });
        match decoded {
            Err(crate::Error::BudgetExceeded(b))
                if matches!(
                    b.kind,
                    crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
                ) =>
            {
                return Ok(None);
            }
            result => result?,
        }
    }
    let mixed_order = decode.ids == DecodeIds::Every && lo < hi;
    for row in (0..lo).chain(hi..unique.len()) {
        if row.is_multiple_of(1024) {
            ctx.check()?;
        }
        let mut bound = 0;
        if !matches!(
            unique[row].tag(),
            Tag::Undef | Tag::Special | Tag::Int | Tag::Double | Tag::Decimal | Tag::Bool
        ) {
            bound = ctx.decoded_bytes(unique[row])?;
            bytes = bytes.saturating_add(bound);
            if let Some(charge) = &mut charge
                && let Err(error) = charge.cover(bytes, step)
            {
                // The mixed ORDER column is optional as a whole, even
                // when its vocabulary part happened to fit. Leave other
                // small trials and mandatory row failures to the caller.
                if (decode.decline || mixed_order) && super::ctx::is_memory_refusal(&error) {
                    ctx.check()?;
                    return Ok(None);
                }
                return Err(error);
            }
        }
        // Local and delta keys also need a transient decode envelope
        // alongside the retained column. Rows can retry without the column.
        vals[row] = match ctx.cursor_value_checked(unique[row]) {
            Err(error) if mixed_order && super::ctx::is_memory_refusal(&error) => {
                ctx.check()?;
                return Ok(None);
            }
            result => result?,
        };
        if bound > 0 {
            let kept = vals[row].as_ref().map_or(0, value_payload);
            bytes = bytes.saturating_sub(bound).saturating_add(kept);
        }
    }
    ctx.check()?;
    drop(unique);
    drop(payloads);
    // The sort keeps the slots, one value per distinct term and the values' payload, and
    // the construction's pairs and distinct ids are gone.
    if let Some(charge) = &mut charge {
        let kept = slots.capacity() as u64 * 4
            + vals.capacity() as u64 * std::mem::size_of::<Option<super::value::Value>>() as u64
            + bytes.saturating_sub(retained_base)
            + 4096;
        // The steps' slack goes too.
        if kept < charge.bytes() {
            charge.resize(kept)?;
        }
    }
    Ok(Some(PerValue {
        vals,
        slot: Some(slots),
        _charge: charge,
    }))
}

/// Decode the sorted distinct base-vocabulary ids `payloads` into `out`, which holds a
/// slot for each, in one parallel pass over pieces of [`DECODE_PIECE`] ids. Each piece
/// reads its numbers from the numeric column and decodes the rest in key order, admitting
/// each value's payload before it builds the value, on a charge of its own on `charge`'s
/// owner that grows a step ahead and exactly when the step is refused. The pieces' charges
/// join `charge` once the pass ends, and their steps' slack is given back.
///
/// The payload bytes, or `None` when the budget refused a payload, which declines the
/// optional decoding. A context without an owner has no charge, and its values are kept
/// uncharged, as eager decoding always kept them.
///
/// It replaces a pass that measured every payload before a second pass decoded it, and
/// the serial placing of the numbers and the decoded values that followed each pass, which
/// made eager `order-by-full` about 3% slower on forge with 12 threads.
fn decode_in_pieces(
    ctx: &Ctx,
    payloads: &[u64],
    out: &mut [Option<super::value::Value>],
    numeric: Option<&crate::vocab::numeric::NumColumn>,
    charge: &mut Option<super::ctx::RetainedCharge>,
) -> Result<Option<u64>> {
    debug_assert_eq!(payloads.len(), out.len());
    let step = ctx.reservation_step().min(4096);
    let refused = std::sync::atomic::AtomicBool::new(false);
    let owner = charge.as_ref();
    // Every piece runs to its end or its first error and returns its charge with it, so
    // that no charge is released while values it admitted are still in `out`.
    let mut pieces: Vec<_> = out
        .par_chunks_mut(DECODE_PIECE)
        .zip(payloads.par_chunks(DECODE_PIECE))
        .map(|(out, piece)| {
            let part = owner.map(|c| c.part(ctx));
            let mut covered = 0u64;
            let mut bytes = 0u64;
            let mut decode = || -> Result<()> {
                ctx.check()?;
                // the payloads to decode and where their values go in `out`
                let (rest, rest_at): (std::borrow::Cow<'_, [u64]>, Option<Vec<usize>>) =
                    match numeric {
                        Some(num) => {
                            let found = num.get_many(piece);
                            let mut rest = Vec::with_capacity(piece.len());
                            let mut rest_at = Vec::with_capacity(piece.len());
                            for (i, (&p, n)) in piece.iter().zip(found).enumerate() {
                                match n.value() {
                                    Some(v) => out[i] = Some(v),
                                    None => {
                                        rest.push(p);
                                        rest_at.push(i);
                                    }
                                }
                            }
                            (rest.into(), Some(rest_at))
                        }
                        None => (piece.into(), None),
                    };
                let mut at = 0usize;
                decode_sorted_keys(ctx, &rest, |_, key| {
                    if at.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    let bound = ctx.value_key_decode_bytes(key)?;
                    bytes = bytes.saturating_add(bound);
                    if let Some(part) = &part
                        && bytes > covered
                    {
                        let ahead = bytes.saturating_add(step);
                        match part.add(ahead - covered) {
                            Ok(()) => covered = ahead,
                            Err(_) => {
                                part.add(bytes - covered).inspect_err(|_| {
                                    refused.store(true, std::sync::atomic::Ordering::Relaxed)
                                })?;
                                covered = bytes;
                            }
                        }
                    }
                    let i = rest_at.as_ref().map_or(at, |r| r[at]);
                    let value = super::ctx::decode_value_key(key);
                    bytes = bytes
                        .saturating_sub(bound)
                        .saturating_add(value_payload(&value));
                    out[i] = Some(value);
                    at += 1;
                    Ok::<_, crate::error::Error>(())
                })?;
                ctx.check()
            };
            let result = decode();
            (result, bytes, covered, part)
        })
        .collect();
    if let Some(at) = pieces.iter().position(|(result, ..)| result.is_err()) {
        let (result, _, _, part) = pieces.swap_remove(at);
        // The values go before the charges that admitted them.
        out.par_iter_mut()
            .with_min_len(PAR_MIN_LEN)
            .for_each(|value| *value = None);
        drop((part, pieces));
        return match result {
            Err(crate::Error::BudgetExceeded(_))
                if refused.load(std::sync::atomic::Ordering::Relaxed) =>
            {
                Ok(None)
            }
            result => result.map(|()| None),
        };
    }
    let (mut payload, mut slack) = (0u64, 0u64);
    for (_, bytes, covered, part) in pieces {
        payload = payload.saturating_add(bytes);
        // only a charged piece covers its payload, a step ahead at most
        if let Some(part) = part {
            slack = slack.saturating_add(covered - bytes);
            if let Some(charge) = charge.as_mut() {
                charge.absorb(part);
            }
        }
    }
    if let Some(charge) = charge.as_mut()
        && slack > 0
    {
        charge.resize(charge.bytes() - slack)?;
    }
    Ok(Some(payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[i64]) -> Vec<Id> {
        v.iter().map(|&i| Id::from_i64(i).unwrap()).collect()
    }

    /// The cursor's key pass reports the exact distinct count of a batch whether or not
    /// the batch is sorted on the key, since BIND reuse admits from that count.
    #[test]
    fn the_cursor_key_pass_counts_sorted_and_unsorted_batches() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let v = ctx.var("k");
        let e = Expr::Var(v);
        let mut t = Table::new(vec![v]);
        t.cols[0] = ids(&(0..4096)
            .map(|i| 5000 + (i % 3) * 100_000)
            .collect::<Vec<_>>());
        t.len = 4096;
        let mut report = Report::default();
        cursor_key_distinct(&ctx, &t, &[&e], v, false, &mut report).unwrap();
        assert_eq!(report.counted(), Some((4096, 3)));
        t.cols[0].sort_unstable();
        t.sorted = vec![v];
        let mut report = Report::default();
        cursor_key_distinct(&ctx, &t, &[&e], v, false, &mut report).unwrap();
        assert_eq!(
            report.counted(),
            Some((4096, 3)),
            "the sorted path counts too"
        );
    }

    #[test]
    fn integer_scan_checks_both_tag_extremes_across_chunks() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let v = ctx.var("k");
        let e = Expr::Var(v);
        let mut t = Table::new(vec![v]);
        t.len = 1025;
        t.cols[0] = vec![Id::from_i64(2).unwrap(); t.len];
        let scan = |t: &Table| {
            cursor_integer_distinct_scan(&ctx, t, &[&e], v, &mut Report::default()).unwrap()
        };
        t.cols[0][1024] = Id::from_i64(9999).unwrap();
        assert!(matches!(scan(&t), IntDistinct::NonDense { runs: Some(2) }));
        t.cols[0].reverse();
        assert!(matches!(scan(&t), IntDistinct::NonDense { runs: None }));
        for at in [0, 1023, 1024] {
            for other in [Id::UNDEF, Id::new(Tag::Vocab, 0)] {
                t.cols[0][at] = other;
                assert!(matches!(scan(&t), IntDistinct::NotInt));
                t.cols[0][at] = Id::from_i64(2).unwrap();
            }
        }
    }

    /// The parallel mapping of a dense range of integers, over several pieces, finds the
    /// distinct values in order and a slot for every row, and declines a range wider than
    /// it maps or a column with another kind of id.
    #[test]
    fn the_parallel_dense_mapping_finds_every_value_and_slot() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let v = ctx.var("k");
        let n = DENSE_PAR_ROWS + 2 * (1 << 16) + 123;
        let vals: Vec<i64> = (0..n).map(|i| 1000 + ((i * 7919) % 97) as i64).collect();
        let mut t = Table::new(vec![v]);
        t.cols[0] = ids(&vals);
        t.len = n;
        let e = Expr::Var(v);
        let mut report = Report::default();
        let d = cursor_integer_distinct(&ctx, &t, &[&e], v, &mut report)
            .unwrap()
            .expect("a dense range maps directly");
        let mut uniq = vals.clone();
        uniq.sort_unstable();
        uniq.dedup();
        let found: Vec<i64> = d.values.cols[0].iter().map(|id| id.as_i64()).collect();
        assert_eq!(found, uniq);
        let slot = d.slot.expect("every row has a slot");
        assert_eq!(slot.len(), n);
        for (row, &x) in vals.iter().enumerate() {
            assert_eq!(uniq[slot[row] as usize], x, "row {row}");
        }
        t.cols[0][n - 1] = Id::from_i64(1000 + DENSE_SPAN as i64).unwrap();
        assert!(
            cursor_integer_distinct(&ctx, &t, &[&e], v, &mut report)
                .unwrap()
                .is_none()
        );
        t.cols[0][n - 1] = Id::UNDEF;
        assert!(
            cursor_integer_distinct(&ctx, &t, &[&e], v, &mut report)
                .unwrap()
                .is_none()
        );
    }

    fn owned(
        store: &crate::store::Store,
        limit: u64,
        values: &[&str],
    ) -> (std::sync::Arc<Ctx>, Vec<Id>) {
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = limit;
        let ids = values
            .iter()
            .map(|v| ctx.intern_value(&super::super::value::Value::Str((*v).into())))
            .collect();
        let ctx = std::sync::Arc::new(ctx);
        ctx.attach_owner();
        (ctx, ids)
    }

    fn column(ctx: &Ctx, ids: Vec<Id>) -> (Table, VarId) {
        let v = ctx.var("k");
        let mut t = Table::new(vec![v]);
        t.len = ids.len();
        t.cols[0] = ids;
        (t, v)
    }

    /// The decoded values of a large column keep a charge for their slots, one value per
    /// distinct term and its payload, not the reservation that building them took.
    #[test]
    fn decoded_keys_keep_only_what_the_sort_holds() {
        let store = crate::store::Store::in_memory(Default::default());
        let (ctx, terms) = owned(&store, 1 << 30, &["a", "b"]);
        let n = 4 * super::super::exec::PAR_THRESHOLD;
        let (t, v) = column(&ctx, (0..n).map(|i| terms[i % 2]).collect());
        let before = ctx.memory_remaining();
        let values = cursor_variable_values(&ctx, &t, &Expr::Var(v))
            .unwrap()
            .expect("a column of local terms decodes per term");
        assert_eq!(values.vals.len(), 2);
        let held = before - ctx.memory_remaining();
        assert!(
            held <= n as u64 * 4 + (64 << 10),
            "{held} bytes kept for {n} rows"
        );
    }

    /// A large column of inline values is left to per-value reuse, which keeps one value
    /// per distinct value rather than one per row.
    #[test]
    fn a_large_inline_column_is_left_to_per_value_reuse() {
        let store = crate::store::Store::in_memory(Default::default());
        let (ctx, _) = owned(&store, 1 << 30, &[]);
        let n = 2 * super::super::exec::PAR_THRESHOLD;
        let (t, v) = column(
            &ctx,
            ids(&(0..n).map(|i| [-1, 1][i % 2]).collect::<Vec<_>>()),
        );
        assert!(
            cursor_variable_values(&ctx, &t, &Expr::Var(v))
                .unwrap()
                .is_none()
        );
        let small = super::super::exec::PAR_THRESHOLD / 2;
        let (t, v) = column(&ctx, t.cols[0][..small].to_vec());
        assert!(
            cursor_variable_values(&ctx, &t, &Expr::Var(v))
                .unwrap()
                .is_some()
        );
    }

    /// The least memory room in which `cursor_variable_values` decodes the column, which is
    /// the peak of its construction, since the built column shrinks its charge.
    fn least_room(ctx: &Ctx, table: &Table) -> u64 {
        let decodes_in = |room: u64| {
            let storage = ctx.charge(ctx.memory_room() - room).unwrap();
            let column = cursor_variable_values(ctx, table, &Expr::Var(table.vars[0]));
            drop(storage);
            matches!(column, Ok(Some(_)))
        };
        let (mut low, mut high) = (0, ctx.memory_room());
        assert!(decodes_in(high));
        while low + 1 < high {
            let mid = low + (high - low) / 2;
            if decodes_in(mid) {
                high = mid;
            } else {
                low = mid;
            }
        }
        high
    }

    #[test]
    fn merge_decode_requires_scratch_and_payload_at_the_same_time() {
        let (store, ids) = vocabulary_column(1);
        let ctx = Ctx::new(store.snapshot());
        let id = ids[0];
        let mut requests = Vec::new();
        let decoded = ctx
            .merge_vocab_value(id, |bound| {
                requests.push(bound);
                Ok(())
            })
            .unwrap()
            .unwrap();
        assert!(matches!(decoded, super::super::value::Value::Str(s) if &*s == "value 000000 "));
        let payload = requests.pop().unwrap();
        let growth = requests.into_iter().max().unwrap();
        let key = crate::id::term_key(&oxrdf::Literal::new_simple_literal("value 000000 ").into());
        assert_eq!(growth, 2 * key.len() as u64);
        assert_eq!(
            payload,
            key.len() as u64 + ctx.value_key_decode_bytes(&key).unwrap()
        );
        for limit in [0, payload - 1] {
            let result = ctx.merge_vocab_value(id, |bound| {
                if bound > limit {
                    Err(crate::Error::Cancelled)
                } else {
                    Ok(())
                }
            });
            assert!(matches!(result, Err(crate::Error::Cancelled)));
        }
    }

    /// A store whose base vocabulary holds `n` distinct simple literals and a few numbers
    /// too large to be inline, with the ids of a column that reads each literal twice and
    /// each number once, in a scrambled order.
    fn vocabulary_column(n: usize) -> (crate::store::Store, Vec<Id>) {
        use crate::io::{RdfFormat, Source};
        use oxrdf::{Literal, NamedNode, Term};
        const INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
        let store = crate::store::Store::in_memory(Default::default());
        let literal = |i: usize| format!("value {i:06} {}", "x".repeat(i % 37));
        let number = |i: usize| format!("{}{i:04}", "9".repeat(30));
        let mut nt = String::new();
        for i in 0..n {
            let o = literal(i);
            nt.push_str(&format!(
                "<http://ex.org/s{i}> <http://ex.org/v> \"{o}\" .\n"
            ));
        }
        for i in 0..n / 8 {
            let o = number(i);
            nt.push_str(&format!(
                "<http://ex.org/n{i}> <http://ex.org/v> \"{o}\"^^<{INTEGER}> .\n"
            ));
        }
        store
            .load_base(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let id = |term: Term| {
            let id = snap.lookup_term(&term).expect("a loaded term");
            assert_eq!(id.tag(), Tag::Vocab, "{term}");
            id
        };
        let mut col: Vec<Id> = (0..2 * n)
            .map(|i| id(Literal::new_simple_literal(literal(i % n)).into()))
            .collect();
        col.extend((0..n / 8).map(|i| {
            id(Literal::new_typed_literal(number(i), NamedNode::new_unchecked(INTEGER)).into())
        }));
        let mut next = 0x9e37_79b9_7f4a_7c15u64;
        for i in (1..col.len()).rev() {
            next ^= next << 13;
            next ^= next >> 7;
            next ^= next << 17;
            col.swap(i, (next % (i as u64 + 1)) as usize);
        }
        (store, col)
    }

    #[test]
    fn nested_triple_bulk_decodes_admit_structure_and_settle_to_the_clone() {
        use crate::io::{RdfFormat, Source};
        use oxrdf::{NamedNode, Term, Triple};
        let store = crate::store::Store::in_memory(Default::default());
        let iri = || NamedNode::new_unchecked("x:a");
        let mut term = Term::NamedNode(iri());
        for _ in 0..24 {
            term = Term::Triple(Box::new(Triple::new(iri(), iri(), term)));
        }
        let nt = format!("<x:s> <x:p> {term} .\n");
        store
            .load_base(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let (ctx, _) = owned(&store, 1 << 26, &[]);
        let id = ctx.snap.lookup_term(&term).unwrap();
        assert_eq!(id.tag(), Tag::Vocab);
        let key = crate::id::term_key(&term);
        let bound = ctx.value_key_decode_bytes(&key).unwrap();
        let payload =
            (crate::access::preparation::term_heap_bytes(&term) + 2 * size_of::<usize>()) as u64;
        assert!(bound > key.len() as u64 * 8 + 128);
        assert!(bound > payload);
        let (t, v) = column(&ctx, vec![id; MIN_ROWS]);
        let before = ctx.live_bytes();
        let values = cursor_variable_values(&ctx, &t, &Expr::Var(v))
            .unwrap()
            .unwrap();
        assert_eq!(
            ctx.live_bytes() - before,
            payload
                + 4096
                + (MIN_ROWS * 4 + size_of::<Option<super::super::value::Value>>()) as u64
        );
        assert!(ctx.mem_peak() >= before + bound);
        drop(values);
        assert_eq!(ctx.live_bytes(), before);

        let mut out = [None];
        let mut charge = ctx.retained_charge(0).unwrap();
        let tight = ctx.charge(ctx.memory_room() - bound + 1).unwrap();
        assert_eq!(
            decode_in_pieces(
                &ctx,
                &[ctx.snap.generation.vocab.rank(id).unwrap().0],
                &mut out,
                None,
                &mut charge
            )
            .unwrap(),
            None
        );
        assert!(out[0].is_none());
        drop(tight);
        assert_eq!(
            decode_in_pieces(
                &ctx,
                &[ctx.snap.generation.vocab.rank(id).unwrap().0],
                &mut out,
                None,
                &mut charge
            )
            .unwrap(),
            Some(payload)
        );
        assert_eq!(ctx.live_bytes() - before, payload);
    }

    #[test]
    fn one_numeric_piece_stays_within_its_admission() {
        use super::super::value::Value;
        use crate::io::{RdfFormat, Source};
        use crate::vocab::numeric::Numeric;
        use oxrdf::{Literal, NamedNode};

        const INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
        const FIRST: i64 = 1 << 59;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path(), Default::default()).unwrap();
        let mut nt = String::new();
        for i in 0..DECODE_PIECE {
            let value = FIRST + i as i64;
            nt.push_str(&format!(
                "<http://ex.org/s{i}> <http://ex.org/v> \"{value}\"^^<{INTEGER}> .\n\
                 <http://ex.org/s{i}> <http://ex.org/v> \"{value}\" .\n"
            ));
        }
        store
            .load_base(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let num = snap.generation.vocab.numeric().expect("numeric column");
        let ids: Vec<_> = (0..DECODE_PIECE)
            .rev()
            .map(|i| {
                let value = FIRST + i as i64;
                let term = Literal::new_typed_literal(
                    value.to_string(),
                    NamedNode::new_unchecked(INTEGER),
                );
                let id = snap.lookup_term(&term.into()).unwrap();
                assert_eq!(id.tag(), Tag::Vocab);
                assert_eq!(
                    num.get(snap.generation.vocab.rank(id).unwrap().0),
                    Numeric::Integer(value)
                );
                id
            })
            .collect();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        pool.install(|| {
            for misses in [0, DECODE_PIECE / 2 + 1, DECODE_PIECE] {
                let (ctx, _) = owned(&store, 1 << 30, &[]);
                let mut input = ids.clone();
                // Interleave numeric hits and simple literals in key order.
                // The middle case crosses a vector growth boundary.
                for i in 0..misses {
                    let row = (i * 17) % DECODE_PIECE;
                    let value = FIRST + (DECODE_PIECE - 1 - row) as i64;
                    let term = Literal::new_simple_literal(value.to_string());
                    let id = snap.lookup_term(&term.into()).unwrap();
                    assert_eq!(id.tag(), Tag::Vocab);
                    assert!(
                        num.get(snap.generation.vocab.rank(id).unwrap().0)
                            .value()
                            .is_none()
                    );
                    input[row] = id;
                }
                let (table, var) = column(&ctx, input);
                let before = ctx.live_bytes();
                let mut result = None;
                let peak = crate::test_alloc::record_peak_live(|| {
                    result = cursor_variable_values(&ctx, &table, &Expr::Var(var)).unwrap();
                });
                let admitted = ctx.mem_peak() - before;
                assert!(
                    peak as u64 <= admitted,
                    "{misses} misses, heap {peak}, admitted {admitted}"
                );
                let values = result.expect("one serial piece");
                assert_eq!(values.vals.len(), DECODE_PIECE);
                for (row, &id) in table.cols[0].iter().enumerate() {
                    match values.get(row) {
                        Some(Value::Integer(n)) => {
                            assert_eq!(id, ids[row]);
                            assert_eq!(i64::from(*n), FIRST + (DECODE_PIECE - 1 - row) as i64);
                        }
                        Some(Value::Str(s)) => {
                            assert_ne!(id, ids[row]);
                            let value = FIRST + (DECODE_PIECE - 1 - row) as i64;
                            assert_eq!(s.as_ref(), value.to_string());
                        }
                        other => panic!("unexpected value {other:?}"),
                    }
                }
                drop(values);
                assert_eq!(ctx.live_bytes(), before);
            }
        });
    }

    #[test]
    fn mixed_order_keys_can_fall_back_to_rows() {
        check_mixed_order(false);
    }

    #[test]
    fn mixed_order_decode_declines_only_when_needed() {
        check_mixed_order(true);
    }

    fn order_strings() -> (crate::store::Store, Vec<Id>) {
        use super::super::value::Value;

        let (store, mut strings) = vocabulary_column(DECODE_PIECE);
        let (setup, _) = owned(&store, 1 << 30, &[]);
        strings.sort_unstable();
        strings.dedup();
        strings
            .retain(|&id| matches!(setup.cursor_value_checked(id).unwrap(), Some(Value::Str(_))));
        assert_eq!(strings.len(), DECODE_PIECE);
        (store, strings)
    }

    #[test]
    fn mixed_local_decode_envelope_can_decline() {
        check_mixed_envelope(Tag::Local, true);
    }

    #[test]
    fn mixed_delta_decode_envelope_can_decline() {
        check_mixed_envelope(Tag::Delta, true);
    }

    #[test]
    fn mixed_local_order_retries_rows() {
        check_mixed_envelope(Tag::Local, false);
    }

    #[test]
    fn mixed_delta_order_retries_rows() {
        check_mixed_envelope(Tag::Delta, false);
    }

    fn check_mixed_envelope(tag: Tag, decode_only: bool) {
        use super::super::plan::{Kind, Node};
        use super::super::pool::QueryPool;
        use crate::Error;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (store, strings) = order_strings();
        let text = "z".repeat(16_384);
        if tag == Tag::Delta {
            crate::sparql::update::update(
                &store,
                &format!("INSERT DATA {{ <urn:s> <urn:p> \"{text}\" }}"),
                &Default::default(),
            )
            .unwrap();
        }
        let term = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(text));
        let fixture = |pooled: bool| {
            let pool = QueryPool::new(4 << 20);
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = 1 << 30;
            if pooled {
                ctx.set_grant(Some(Arc::new(pool.empty_grant())));
            }
            let ctx = ctx.into_shared();
            let last = ctx.intern_term(&term);
            assert_eq!(last.tag(), tag);
            assert_eq!(ctx.decoded_bytes(last).unwrap(), 131_216);
            let mut expected = strings.clone();
            expected.push(last);
            let (table, var) = column(&ctx, expected.iter().rev().copied().collect());
            ctx.release_work();
            (pool, ctx, table, var, expected)
        };
        let workers = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        workers.install(|| {
            for pooled in [false, true] {
                // The retained payload fits at 860,000. A separate
                // 264,224-byte decode envelope needs the extra room.
                for room in [860_000, 1_300_000, 400_000] {
                    if decode_only && room == 400_000 {
                        continue;
                    }
                    let (pool, ctx, table, var, expected) = fixture(pooled);
                    let limit = if pooled {
                        pool.capacity()
                    } else {
                        ctx.mem_limit
                    };
                    let sort = if decode_only {
                        0
                    } else {
                        4097 * 16 + 40 + 1152
                    };
                    let hold = ctx.charge(limit - ctx.live_bytes() - room - sort).unwrap();
                    let before = ctx.live_bytes();
                    let grows = Arc::new(AtomicUsize::new(0));
                    let count = grows.clone();
                    ctx.on_decode_grow(move || {
                        count.fetch_add(1, Ordering::Relaxed);
                    });
                    if decode_only {
                        let values = cursor_variable_values(&ctx, &table, &Expr::Var(var)).unwrap();
                        assert_eq!(values.is_some(), room == 1_300_000);
                        assert_eq!(grows.load(Ordering::Relaxed), 1);
                        if let Some(values) = values {
                            assert_eq!(values.get(0).as_ref().unwrap().to_term(), term);
                        }
                    } else {
                        let node = Node::leaf(
                            Kind::OrderBy {
                                keys: vec![(Expr::Var(var), true)],
                                limit: None,
                            },
                            vec![var],
                            table.len() as f64,
                            String::new(),
                        );
                        let result = super::super::exec::apply_blocking(
                            &ctx,
                            &node,
                            table,
                            &mut Report::default(),
                        );
                        if room == 400_000 {
                            // With the optional base refused, even the
                            // mandatory first row cannot fund its decode.
                            let kind = if pooled {
                                crate::BudgetKind::ServerMemory
                            } else {
                                crate::BudgetKind::Memory
                            };
                            assert!(
                                matches!(result, Err(Error::BudgetExceeded(b)) if b.kind == kind)
                            );
                            assert_eq!(grows.load(Ordering::Relaxed), 1);
                        } else {
                            assert_eq!(result.unwrap().cols[0], expected);
                            // The first row is the longest key. Only
                            // fallback attempts its reservation twice.
                            assert_eq!(
                                grows.load(Ordering::Relaxed),
                                if room == 860_000 { 2 } else { 1 }
                            );
                        }
                    }
                    ctx.check().unwrap();
                    ctx.release_work();
                    assert_eq!(ctx.live_bytes(), before);
                    drop(hold);
                    drop(ctx);
                    assert_eq!(pool.granted(), 0);
                }
            }
            if decode_only {
                for cancel in [true, false] {
                    let (_, ctx, table, var, _) = fixture(false);
                    let _hold = ctx.charge(ctx.memory_room() - 2_400_000).unwrap();
                    let before = ctx.live_bytes();
                    let weak = Arc::downgrade(&ctx);
                    // Introduce a competing error after the decoder's
                    // initial check but before its refused reservation.
                    ctx.on_decode_grow(move || {
                        let ctx = weak.upgrade().unwrap();
                        if cancel {
                            ctx.cancel.store(true, Ordering::Relaxed);
                        } else {
                            ctx.fail_memory(&ctx.memory_exceeded(u64::MAX));
                        }
                    });
                    let result = cursor_variable_values(&ctx, &table, &Expr::Var(var));
                    if cancel {
                        assert!(matches!(result, Err(Error::Cancelled)));
                    } else {
                        assert!(matches!(result, Err(Error::BudgetExceeded(b))
                            if b.kind == crate::BudgetKind::Memory && b.requested == u64::MAX));
                    }
                    ctx.release_work();
                    assert_eq!(ctx.live_bytes(), before);
                }
            }
        });
    }

    fn check_mixed_order(decode_only: bool) {
        use super::super::plan::{Kind, Node};

        let (store, strings) = order_strings();
        let mut blanks: Vec<_> = (0..2048).map(Id::bnode).collect();
        let mut input = strings.clone();
        input.reverse();
        input.extend_from_slice(&blanks);
        blanks.sort_by_cached_key(|id| crate::id::bnode_label(id.payload()));
        let mut expected = blanks;
        expected.extend(strings);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        pool.install(|| {
            for (extra, bulk) in [(0, false), (1_000_000, true)] {
                let (ctx, _) = owned(&store, 1 << 30, &[]);
                let (table, var) = column(&ctx, input.clone());
                if decode_only {
                    let boundary = least_room(&ctx, &table);
                    let room = if bulk { boundary } else { boundary - 1 };
                    let _hold = ctx.charge(ctx.memory_room() - room).unwrap();
                    let before = ctx.live_bytes();
                    let result = cursor_variable_values(&ctx, &table, &Expr::Var(var)).unwrap();
                    assert_eq!(result.is_some(), bulk);
                    drop(result);
                    ctx.check().unwrap();
                    assert_eq!(ctx.live_bytes(), before);
                    continue;
                }

                let node = Node::leaf(
                    Kind::OrderBy {
                        keys: vec![(Expr::Var(var), true)],
                        limit: None,
                    },
                    vec![var],
                    table.len() as f64,
                    String::new(),
                );
                // Position and output buffers overlap the decoded values.
                let _hold = ctx
                    .charge(ctx.memory_room() - (690_000 + 6144 * 16 + 40 + 1152 + extra))
                    .unwrap();
                let before = ctx.live_bytes();
                let sorted =
                    super::super::exec::apply_blocking(&ctx, &node, table, &mut Report::default())
                        .unwrap();
                assert_eq!(sorted.cols[0], expected);
                drop(sorted);
                ctx.check().unwrap();
                ctx.release_work();
                assert_eq!(ctx.live_bytes(), before);
            }
        });
    }

    #[test]
    fn one_vocabulary_piece_needs_no_parallel_scratch() {
        let (store, mut ids) = vocabulary_column(DECODE_PIECE);
        let (ctx, _) = owned(&store, 1 << 30, &[]);
        ids.sort_unstable();
        ids.dedup();
        ids.retain(|&id| {
            matches!(
                ctx.cursor_value_checked(id).unwrap(),
                Some(super::super::value::Value::Str(_))
            )
        });
        assert_eq!(ids.len(), DECODE_PIECE);
        let payload: u64 = ids.iter().map(|&id| ctx.decoded_bytes(id).unwrap()).sum();
        let (table, var) = column(&ctx, ids);
        // Allow the sorted decode's base, every key's full envelope,
        // one reservation step and a step for vocabulary scratch.
        let room = DECODE_PIECE as u64 * (128 + 8) + 4096 + payload + 2 * ctx.reservation_step();
        let _hold = ctx.charge(ctx.memory_room() - room).unwrap();
        let values = cursor_variable_values(&ctx, &table, &Expr::Var(var))
            .unwrap()
            .expect("one serial piece fits");
        assert_eq!(values.vals.len(), DECODE_PIECE);
        assert!(values.vals.iter().all(Option::is_some));
    }

    /// A column with more distinct base-vocabulary terms than one piece decodes them in
    /// parallel pieces, in place and in key order, to the values that decoding each term
    /// alone gives, and keeps their payload charged without the steps' slack.
    #[test]
    fn vocabulary_keys_decode_in_pieces_with_their_payload_charged() {
        let n = 3 * DECODE_PIECE + 17;
        let (store, col) = vocabulary_column(n);
        let (ctx, _) = owned(&store, 1 << 30, &[]);
        let (t, v) = column(&ctx, col);
        let before = ctx.live_bytes();
        let values = cursor_variable_values(&ctx, &t, &Expr::Var(v))
            .unwrap()
            .expect("a large column decodes per term");
        assert_eq!(values.vals.len(), n + n / 8);
        let held = ctx.live_bytes() - before;
        // Arc<str> retains the text, its two counters and alignment padding.
        let payload: u64 = values
            .vals
            .iter()
            .flatten()
            .filter_map(|value| match value {
                super::super::value::Value::Str(s) => {
                    Some((s.len() as u64 + 16).next_multiple_of(8))
                }
                _ => None,
            })
            .sum();
        let slots = t.len() as u64 * 4
            + values.vals.capacity() as u64
                * std::mem::size_of::<Option<super::super::value::Value>>() as u64;
        assert!(
            held >= slots + payload,
            "{held} bytes held for {payload} of payload"
        );
        assert!(
            held <= slots + payload + (n as u64 / 8) * 1024 + 4096,
            "{held} bytes held for {payload} of payload and {slots} of slots"
        );
        // decoding each term alone, which leaves the value cache as it is
        for (row, &id) in t.cols[0].iter().enumerate() {
            let alone = ctx.cursor_value_checked(id).unwrap();
            assert_eq!(
                format!("{:?}", values.get(row)),
                format!("{alone:?}"),
                "row {row}"
            );
        }
        drop(values);
        ctx.release_work();
        assert_eq!(ctx.live_bytes(), before);
    }

    /// Below the room its pieces need, the parallel decoding of a large column of
    /// base-vocabulary terms declines or fails with the budget, keeps no charge and
    /// leaves no failure behind, and the column decodes once the room is back.
    #[test]
    fn a_refused_vocabulary_payload_keeps_no_charge() {
        let (store, col) = vocabulary_column(2 * DECODE_PIECE);
        let (ctx, _) = owned(&store, 1 << 30, &[]);
        let (t, _) = column(&ctx, col);
        // The room the pieces take depends on how their steps interleave, by up to a
        // step per piece, so half of the least room seen is below what any order needs.
        let peak = least_room(&ctx, &t);
        let storage = ctx.charge(ctx.memory_room() - peak / 2).unwrap();
        let before = ctx.live_bytes();
        let refused = cursor_variable_values(&ctx, &t, &Expr::Var(t.vars[0]));
        assert!(
            matches!(refused, Ok(None) | Err(crate::Error::BudgetExceeded(_))),
            "{:?}",
            refused.map(|v| v.map(|v| v.vals.len()))
        );
        assert_eq!(ctx.live_bytes(), before, "the refusal kept its charge");
        assert!(ctx.check_memory_failure().is_ok());
        drop(storage);
        assert!(
            cursor_variable_values(&ctx, &t, &Expr::Var(t.vars[0]))
                .unwrap()
                .is_some()
        );
    }

    /// A piece whose payload the budget refuses after pieces wrote values clears every
    /// value before any piece's charge goes, declines the decoding and keeps no charge,
    /// and a context without an owner decodes the same column uncharged.
    #[test]
    fn a_refused_piece_clears_the_values_before_their_charges() {
        let (store, col) = vocabulary_column(4 * DECODE_PIECE);
        let (ctx, _) = owned(&store, 1 << 30, &[]);
        let mut payloads: Vec<u64> = col
            .iter()
            .map(|id| ctx.snap.generation.vocab.rank(*id).unwrap().0)
            .collect();
        payloads.sort_unstable();
        payloads.dedup();
        let numeric = ctx.snap.generation.vocab.numeric();
        let mut out = vec![None; payloads.len()];
        let mut charge = ctx.retained_charge(4096).unwrap();
        let storage = ctx.charge(ctx.memory_room() - 300_000).unwrap();
        let before = ctx.live_bytes();
        assert!(matches!(
            decode_in_pieces(&ctx, &payloads, &mut out, numeric, &mut charge),
            Ok(None)
        ));
        assert!(out.iter().all(Option::is_none));
        assert_eq!(ctx.live_bytes(), before);
        assert_eq!(charge.as_ref().map(|c| c.bytes()), Some(4096));
        drop((storage, charge));
        let unowned = Ctx::new(store.snapshot());
        let mut none = None;
        let payload = decode_in_pieces(&unowned, &payloads, &mut out, numeric, &mut none)
            .unwrap()
            .expect("an uncharged decoding");
        assert!(payload > 0);
        assert!(out.iter().all(Option::is_some));
        assert_eq!(unowned.live_bytes(), 0);
    }

    /// A refused payload charge of query-local terms in a large input declines the
    /// decoding, which is optional, instead of failing the query.
    #[test]
    fn a_refused_local_payload_declines_the_decoding() {
        let store = crate::store::Store::in_memory(Default::default());
        let n = 2 * super::super::exec::PAR_THRESHOLD;
        let fixture = || {
            let (ctx, terms) = owned(&store, 1 << 30, &["local"]);
            // the cursor's value cache holds the term, so the payload is the last charge
            assert!(ctx.value(terms[0]).is_some());
            let (t, _) = column(&ctx, vec![terms[0]; n]);
            (ctx, t)
        };
        let (measure, measured) = fixture();
        let peak = least_room(&measure, &measured);
        drop(measure);

        let (ctx, t) = fixture();
        let payload = ctx.decoded_bytes(t.cols[0][0]).unwrap();
        assert!(payload > 0);
        // the reservation for building the values fits, and the payload does not
        let storage = ctx.charge(ctx.memory_room() - (peak - 1)).unwrap();
        let before = ctx.live_bytes();
        assert!(
            cursor_variable_values(&ctx, &t, &Expr::Var(t.vars[0]))
                .unwrap()
                .is_none()
        );
        assert_eq!(ctx.live_bytes(), before, "the refusal kept its charge");
        assert!(ctx.check_memory_failure().is_ok());
        drop(storage);
        assert!(
            cursor_variable_values(&ctx, &t, &Expr::Var(t.vars[0]))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn estimates_follow_repeats() {
        // small columns are counted exactly
        assert_eq!(estimate_distinct(&ids(&[1, 2, 2, 3])), 3);
        // runs bound the count
        let runs: Vec<i64> = (0..100_000).map(|i| i / 10).collect();
        assert!(estimate_distinct(&ids(&runs)) <= 10_000);
        // every value different: no evidence of repeats
        let all: Vec<i64> = (0..100_000).map(|i| (i * 7919) % 100_003).collect();
        assert_eq!(estimate_distinct(&ids(&all)), 100_000);
        // scattered repeats of a few hundred values
        let few: Vec<i64> = (0..100_000).map(|i| (i * 7919) % 300).collect();
        assert!(estimate_distinct(&ids(&few)) < 1000);
        // scattered repeats, five of each
        let five: Vec<i64> = (0..100_000).map(|i| (i * 7919) % 20_000).collect();
        let e = estimate_distinct(&ids(&five));
        assert!(e < 50_000, "{e}");
    }

    #[test]
    fn impure_calls_are_found_anywhere() {
        let call = |f: Function, args: Vec<Expr>| Expr::Call(Func::Builtin(f), args);
        let rand = call(Function::Rand, vec![]);
        assert_eq!(impurity(&rand), Some("RAND"));
        let nested = Expr::Arith(
            Box::new(Expr::Var(0)),
            Box::new(call(Function::Abs, vec![rand])),
            super::super::expr::ArithOp::Add,
        );
        assert_eq!(impurity(&nested), Some("RAND"));
        let bnode = call(Function::BNode, vec![Expr::Var(0)]);
        assert_eq!(impurity(&bnode), Some("BNODE"));
        // NOW is fixed for a query
        assert_eq!(impurity(&call(Function::Now, vec![])), None);
        assert_eq!(impurity(&call(Function::UCase, vec![Expr::Var(1)])), None);
    }

    /// An EXISTS does not hide the calls beside it, and counts itself only when its
    /// pattern holds a call or a SERVICE that can be observed.
    #[test]
    fn observable_calls_are_found_beside_and_inside_an_exists() {
        use super::super::expr::ExistsSpec;
        use spargebra::algebra::{Expression, GraphPattern};
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let observable = |e: &Expr| observable(&ctx, e);
        let exists = |filter: Option<Expression>| {
            let bgp = GraphPattern::Bgp {
                patterns: Vec::new(),
            };
            let pattern = match filter {
                Some(expr) => GraphPattern::Filter {
                    expr,
                    inner: Box::new(bgp),
                },
                None => bgp,
            };
            Expr::Exists(std::sync::Arc::new(ExistsSpec::new(
                pattern,
                super::super::plan::ActiveGraph::Default,
                vec![0],
                Vec::new(),
            )))
        };
        let custom = |iri: &str| {
            Expression::FunctionCall(
                Function::Custom(oxrdf::NamedNode::new(iri).unwrap()),
                vec![Expression::Variable(oxrdf::Variable::new("x").unwrap())],
            )
        };
        let plain = exists(None);
        assert_eq!(impurity(&plain), Some("EXISTS"));
        assert_eq!(observable(&plain), None);
        let rand = Expr::Call(Func::Builtin(Function::Rand), vec![]);
        let beside = Expr::Or(Box::new(plain.clone()), Box::new(rand.clone()));
        // The first impurity is the EXISTS, which hides the call from `impurity`.
        assert_eq!(impurity(&beside), Some("EXISTS"));
        assert_eq!(observable(&beside), Some("RAND"));
        let apply = Expr::Call(
            Func::Ext(format!("{}wait", super::super::expr::AFN)),
            vec![],
        );
        let nested = Expr::If(
            Box::new(plain.clone()),
            Box::new(Expr::Var(0)),
            Box::new(Expr::Not(Box::new(apply))),
        );
        assert_eq!(observable(&nested), Some("side effects"));
        let inside = "a call in an EXISTS";
        assert_eq!(observable(&exists(Some(custom("urn:f")))), Some(inside));
        let rand_inside = Expression::FunctionCall(Function::Rand, Vec::new());
        assert_eq!(observable(&exists(Some(rand_inside))), Some(inside));
        // An EXISTS in the pattern of an EXISTS is searched too.
        let deep = Expression::Exists(Box::new(GraphPattern::Filter {
            expr: custom("urn:f"),
            inner: Box::new(GraphPattern::Bgp {
                patterns: Vec::new(),
            }),
        }));
        assert_eq!(observable(&exists(Some(deep))), Some(inside));
        let cast = custom("http://www.w3.org/2001/XMLSchema#integer");
        assert_eq!(observable(&exists(Some(cast))), None);
        // A name in the XSD namespace that is not a supported cast can be a registered
        // scalar, so it counts.
        let named = custom("http://www.w3.org/2001/XMLSchema#myCallback");
        assert_eq!(observable(&exists(Some(named))), Some(inside));
        let ucase = Expression::FunctionCall(Function::UCase, Vec::new());
        assert_eq!(observable(&exists(Some(ucase))), None);
        assert_eq!(observable(&Expr::Var(0)), None);
        // The offset is read at each call, including inside a larger expression.
        for name in ["system-timezone", "nowtz"] {
            let zone = Expr::Call(
                Func::Ext(format!("{}{name}", super::super::expr::AFN)),
                vec![],
            );
            let beside = Expr::And(Box::new(Expr::Var(0)), Box::new(zone));
            assert_eq!(impurity(&beside), Some("the system's timezone"), "{name}");
            assert!(!repeatable(&beside));
            assert!(input(&[&beside]).is_err());
            assert_eq!(observable(&beside), Some("the system's timezone"), "{name}");
        }
    }

    /// A query that references a registration is observable whatever the condition
    /// holds, and so is an EXISTS whose pattern references one in a context that was
    /// not configured for the query: a property function in a triple pattern, an
    /// aggregate tested by a HAVING, a scalar under an XSD name, and each inside the
    /// pattern of another EXISTS.
    #[test]
    fn a_registration_in_the_query_or_in_an_exists_is_observable() {
        use super::super::expr::ExistsSpec;
        use super::super::extensions::{
            AggregateAccumulator, AggregateContext, AggregateDescriptor, ArgumentShape,
            ExtensionRegistry, PropertyContext, PropertyDescriptor, PropertyFunction,
            PropertyInput, PropertyPosition, PropertyStream, ScalarContext, ScalarDescriptor,
            ScalarError, ScalarResult,
        };
        use spargebra::algebra::{Expression, GraphPattern};
        const SCALAR: &str = "http://www.w3.org/2001/XMLSchema#myCallback";
        struct Refuses;
        impl PropertyFunction for Refuses {
            fn open<'q>(
                &self,
                _: PropertyContext<'q>,
                _: PropertyInput,
            ) -> std::result::Result<Box<dyn PropertyStream + 'q>, ScalarError> {
                Err(ScalarError::Expression)
            }
        }
        let mut registry = ExtensionRegistry::builder();
        registry
            .register_scalar(
                ScalarDescriptor::new(
                    SCALAR,
                    1..=1,
                    |_: &ScalarContext<'_>, args: &[oxrdf::Term]| -> ScalarResult {
                        Ok(args[0].clone())
                    },
                )
                .unwrap(),
            )
            .unwrap()
            .register_aggregate(
                AggregateDescriptor::new("urn:agg", 1, |_: &AggregateContext<'_>| {
                    Err::<Box<dyn AggregateAccumulator>, _>(ScalarError::Expression)
                })
                .unwrap(),
            )
            .unwrap()
            .register_property(
                PropertyDescriptor::new(
                    "urn:property",
                    ArgumentShape::Term,
                    ArgumentShape::Term,
                    vec![PropertyPosition::Subject(0)],
                    vec![PropertyPosition::Object(0)],
                    Refuses,
                )
                .unwrap(),
            )
            .unwrap();
        let registry = registry.build();
        let store = crate::store::Store::in_memory(Default::default());
        // The pattern of the first EXISTS in the OPTIONAL condition of `query`.
        fn condition(p: &GraphPattern) -> Option<&GraphPattern> {
            match p {
                GraphPattern::LeftJoin {
                    expression: Some(Expression::Exists(inner)),
                    ..
                } => Some(inner),
                GraphPattern::Project { inner, .. }
                | GraphPattern::Distinct { inner }
                | GraphPattern::Filter { inner, .. } => condition(inner),
                _ => None,
            }
        }
        let cases = [
            ("no registration", "?r <urn:p> ?k FILTER(?k > 1)", false),
            ("scalar", "?r <urn:p> ?k FILTER(<{SCALAR}>(?k))", true),
            ("property function", "?r <urn:property> ?k", true),
            (
                "aggregate in HAVING",
                "SELECT ?r { ?r <urn:p> ?k } GROUP BY ?r HAVING(AGG <urn:agg>(?k) > 1)",
                true,
            ),
            (
                "nested property function",
                "?r <urn:p> ?k FILTER NOT EXISTS { ?k <urn:property> ?x }",
                true,
            ),
            (
                "nested aggregate",
                "?r <urn:p> ?k FILTER EXISTS { SELECT ?k { ?k <urn:p> ?x } GROUP BY ?k \
                 HAVING(AGG <urn:agg>(?x) > 1) }",
                true,
            ),
        ];
        for (name, exists, references) in cases {
            let query = format!(
                "SELECT * {{ ?key <urn:l> ?left OPTIONAL {{ ?key <urn:r> ?r FILTER EXISTS {{ {} }} }} }}",
                exists.replace("{SCALAR}", SCALAR)
            );
            let parsed = super::super::parse_query(&query, None, &[]).unwrap();
            let spargebra::Query::Select { pattern, .. } = &parsed else {
                unreachable!()
            };
            let inner = condition(pattern).unwrap_or_else(|| panic!("{name}: {pattern:?}"));
            let spec = |ctx: &Ctx| {
                Expr::Exists(std::sync::Arc::new(ExistsSpec::new(
                    inner.clone(),
                    super::super::plan::ActiveGraph::Default,
                    vec![ctx.var("r")],
                    Vec::new(),
                )))
            };
            // The query's own context: the flag covers every condition of the query.
            let mut ctx = Ctx::new(store.snapshot());
            ctx.extensions = Some(registry.clone());
            ctx.configure_extensions(pattern);
            assert_eq!(ctx.calls_extensions, references, "{name}");
            assert_eq!(
                observable(&ctx, &Expr::Var(0)).is_some(),
                references,
                "{name}"
            );
            assert_eq!(
                observable(&ctx, &spec(&ctx)).is_some(),
                references,
                "{name}"
            );
            // A context with the registry that was not configured for this query.
            let mut bare = Ctx::new(store.snapshot());
            bare.extensions = Some(registry.clone());
            assert_eq!(observable(&bare, &Expr::Var(0)), None, "{name}");
            assert_eq!(
                observable(&bare, &spec(&bare)).is_some(),
                references,
                "{name}"
            );
        }
    }

    #[test]
    fn volatile_extension_aliases_and_dynamic_calls_are_not_pure() {
        for (base, local, reason) in [
            (super::super::expr::AFN, "uuid", "UUID"),
            (super::super::expr::AFN, "struuid", "STRUUID"),
            (super::super::expr::AFN, "eval", "dynamic function"),
            (super::super::expr::FN, "apply", "dynamic function"),
            (super::super::expr::AFN, "wait", "side effects"),
            (super::super::expr::AFN, "print", "side effects"),
            (super::super::expr::AFN, "execTime", "side effects"),
        ] {
            let e = Expr::Call(Func::Ext(format!("{base}{local}")), vec![Expr::Var(1)]);
            assert_eq!(impurity(&e), Some(reason));
            assert!(eligible(&[&e]).is_err());
        }
        for (base, local) in [
            (super::super::expr::FN, "upper-case"),
            (super::super::expr::AFN, "strlen"),
        ] {
            let e = Expr::Call(Func::Ext(format!("{base}{local}")), vec![Expr::Var(1)]);
            assert_eq!(impurity(&e), None);
            assert_eq!(eligible(&[&e]).unwrap(), Some(1));
        }
    }

    fn cursor_with_late_longer_local_key() -> (std::sync::Arc<Ctx>, Table, [Id; 2]) {
        let store = crate::store::Store::in_memory(Default::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 16 << 20;
        // Both decode envelopes must exceed the earlier row-pair sort
        // allocation, so the late three-byte increase sets the peak.
        let short = ctx.intern_value(&super::super::value::Value::Str("s".repeat(4096).into()));
        let long = ctx.intern_value(&super::super::value::Value::Str("l".repeat(4099).into()));
        assert_eq!((short.tag(), long.tag()), (Tag::Local, Tag::Local));
        let var = ctx.var("key");
        ctx.enable_cursor_accounting().unwrap();
        let ctx = std::sync::Arc::new(ctx);
        ctx.attach_owner();
        let mut table = Table::new(vec![var]);
        table.cols[0] = vec![short; MIN_ROWS];
        table.cols[0][MIN_ROWS - 1] = long;
        table.len = MIN_ROWS;
        (ctx, table, [short, long])
    }

    #[test]
    fn a_refused_order_decode_leaves_the_cursor_healthy_for_a_smaller_trial() {
        // Measure actual admitted column/decode ownership in a separate real
        // cursor; do not duplicate the bulk decoder's estimate in the fixture.
        let (measure, measured_table, [short, long]) = cursor_with_late_longer_local_key();
        assert!(measure.cursor_value_checked(short).unwrap().is_some());
        let before_long = measure.live_bytes();
        assert!(measure.cursor_value_checked(long).unwrap().is_some());
        let increment = measure.live_bytes() - before_long;
        assert_eq!(increment, 24);
        let column_bytes = least_room(&measure, &measured_table);
        drop(measure);

        let (ctx, table, [short, _]) = cursor_with_late_longer_local_key();
        let input = ctx.charge(table.mem_bytes()).unwrap();
        assert!(ctx.cursor_value_checked(short).unwrap().is_some());
        let trial_storage = ctx.charge(ctx.memory_room() - column_bytes).unwrap();
        let before_trial = ctx.live_bytes();
        let result = cursor_variable_values(&ctx, &table, &Expr::Var(table.vars[0]));
        assert!(matches!(result, Err(crate::Error::BudgetExceeded(b))
            if b.kind == crate::BudgetKind::Memory && b.limit == 16 << 20 && b.requested == (16 << 20) + increment));
        assert_eq!(
            ctx.live_bytes(),
            before_trial,
            "refused column leaked trial ownership"
        );
        assert!(
            ctx.check_memory_failure().is_ok(),
            "recoverable ORDER decoding poisoned the cursor before its smaller trial"
        );
        drop(trial_storage);
        let values = cursor_variable_values(&ctx, &table, &Expr::Var(table.vars[0]))
            .unwrap()
            .unwrap();
        for row in 0..table.len {
            let expected = if row + 1 == table.len {
                "l".repeat(4099)
            } else {
                "s".repeat(4096)
            };
            assert_eq!(
                values.get(row).as_ref().unwrap().to_term(),
                oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(expected))
            );
        }
        drop(values);
        drop(input);
        assert!(ctx.check_memory_failure().is_ok());
        assert!(ctx.mem_peak() <= 16 << 20);
    }

    #[test]
    fn infallible_decode_failure_stays_sticky_after_other_storage_releases() {
        let (ctx, _, [short, long]) = cursor_with_late_longer_local_key();
        assert!(ctx.value(short).is_some());
        let storage = ctx.charge(ctx.memory_room() - 8).unwrap();
        assert!(ctx.value(long).is_none());
        assert!(
            matches!(ctx.check_memory_failure(), Err(crate::Error::BudgetExceeded(b))
            if b.kind == crate::BudgetKind::Memory)
        );
        drop(storage);
        assert!(
            matches!(ctx.check_memory_failure(), Err(crate::Error::BudgetExceeded(b))
            if b.kind == crate::BudgetKind::Memory)
        );
    }

    #[test]
    fn id_only_filters_bypass_both_distinct_passes() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let iri = ctx.intern_iri_checked("urn:value").unwrap();
        for len in [4096, 32768] {
            let (table, v) = column(&ctx, vec![iri; len]);
            let eq = Expr::Eq(Box::new(Expr::Var(v)), Box::new(Expr::Const(iri)));
            let ne = Expr::Not(Box::new(eq.clone()));
            let mut report = Report::default();
            for predicate in [eq, ne] {
                assert!(
                    filter(&ctx, &table, &[predicate], &mut report)
                        .unwrap()
                        .is_none()
                );
                assert_eq!(report.counted(), None);
            }
            let lit = Expr::Eq(
                Box::new(Expr::Var(v)),
                Box::new(Expr::Const(Id::from_i64(1).unwrap())),
            );
            let mut vars = Vec::new();
            super::super::expr::value_vars(&lit, &ctx, &mut vars);
            assert_eq!(vars, [v]);
        }
    }

    #[test]
    fn cursor_key_distinct_handles_monotone_and_unsorted_rejections() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let v = ctx.var("k");
        let e = Expr::Var(v);

        // Monotonically non-decreasing without t.sorted metadata, rejected (> 3/4 distinct)
        let mut t = Table::new(vec![v]);
        t.cols[0] = ids(&(0..4096).map(|i| i * 100).collect::<Vec<_>>());
        t.len = 4096;
        let mut report = Report::default();
        let d = cursor_key_distinct(&ctx, &t, &[&e], v, false, &mut report).unwrap();
        assert!(d.is_none());
        assert_eq!(report.counted(), Some((4096, 4096)));

        // Monotonically non-decreasing without t.sorted metadata, accepted (stride-2 = 2048 distinct)
        t.cols[0] = ids(&(0..4096).map(|i| (i / 2) * 1000).collect::<Vec<_>>());
        let mut report = Report::default();
        let d = cursor_key_distinct(&ctx, &t, &[&e], v, false, &mut report)
            .unwrap()
            .expect("monotone repeats should be admitted");
        assert_eq!(report.counted(), Some((4096, 2048)));
        assert_eq!(d.values.len, 2048);
        let slots = d.slot.as_ref().unwrap();
        for (row, &id) in t.cols[0].iter().enumerate() {
            assert_eq!(d.values.cols[0][slots[row] as usize], id);
        }

        // Unsorted high-distinct rejected without allocating uniq/slot
        t.cols[0] = ids(&(0..4096)
            .map(|i| ((i * 2654435761u64) % 4096) as i64 * 100)
            .collect::<Vec<_>>());
        let mut report = Report::default();
        let d = cursor_key_distinct(&ctx, &t, &[&e], v, false, &mut report).unwrap();
        assert!(d.is_none());
        assert_eq!(report.counted(), Some((4096, 4096)));
    }

    /// Two pieces of a grouped BIND's input, each with 16,384 distinct values, whose
    /// union has 16,385: each task's map is valid, the merge stops at 16,384 ids in the
    /// larger map rather than growing past it, and the rows are left to be bound one by
    /// one.
    #[test]
    fn grouped_counts_merge_stops_at_the_cap() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let v = ctx.var("k");
        let e = Expr::Call(Func::Builtin(Function::Abs), vec![Expr::Var(v)]);
        assert!(matches!(eligible(&[&e]), Ok(Some(_))));
        let n = 2 * COUNT_PIECE;
        // The rows that the estimate samples take two values that alternate, so that it
        // finds few values, and the other rows take each piece's values once.
        let sampled: FxHashSet<usize> = (0..SAMPLE)
            .map(|k| {
                let (lo, hi) = (k * n / SAMPLE, (k + 1) * n / SAMPLE);
                let r = (k as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 11;
                lo + (r % (hi - lo) as u64) as usize
            })
            .collect();
        let mut col = Vec::with_capacity(n);
        for p in 0..2i64 {
            // piece 0 takes 0..16,382 and piece 1 takes 1..16,383, beside -1 and -2
            let mut next = p;
            for i in 0..COUNT_PIECE {
                let row = p as usize * COUNT_PIECE + i;
                if !sampled.contains(&row) && next < p + (HASH_DISTINCT as i64 - 2) {
                    col.push(next);
                    next += 1;
                } else {
                    col.push(-1 - (row % 2) as i64);
                }
            }
            assert_eq!(next, p + HASH_DISTINCT as i64 - 2);
        }
        let col = ids(&col);
        assert!(
            estimate_distinct(&col) <= HASH_DISTINCT,
            "the estimate's sample, which this test mirrors, must see few values"
        );
        let tally = |piece: &[Id], base: usize| {
            let mut t = Tally {
                map: Counts::default(),
                charge: ctx.charge(0).unwrap(),
            };
            for (i, &id) in piece.iter().enumerate() {
                assert!(t.count(id, 1, base + i), "a piece alone fits");
            }
            t
        };
        let a = tally(&col[..COUNT_PIECE], 0);
        let b = tally(&col[COUNT_PIECE..], COUNT_PIECE);
        assert_eq!((a.map.len(), b.map.len()), (HASH_DISTINCT, HASH_DISTINCT));
        let Err(merged) = merge_tallies(a, b) else {
            panic!("16,385 ids were merged into one map");
        };
        assert_eq!(merged.map.len(), HASH_DISTINCT);
        drop(merged);
        let mut t = Table::new(vec![v]);
        t.cols[0] = col;
        t.len = n;
        let mut report = Report::default();
        let counts = grouped_counts(&ctx, &t, &e, &mut report, |_| {
            panic!("no value is evaluated once the counts decline")
        })
        .unwrap();
        assert!(counts.is_none());
        assert_eq!(
            report.counted(),
            None,
            "nothing is recorded for the bound rows"
        );
    }
}
