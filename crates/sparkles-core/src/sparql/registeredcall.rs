//! Column-wise evaluation of registered scalar calls (P03 §3).
//!
//! An operator that evaluates an expression on every row of a batch hands the registered
//! calls that every row reaches to their functions in batches of rows, and evaluates the
//! rest of the expression from their results. For a callback in another language this
//! makes one crossing per batch instead of one per row.
//!
//! [`Plan`] takes a call out of an expression only where the evaluator would reach it
//! before any choice: the whole expression, the operands of an arithmetic operator or
//! comparison, the first operand of `&&`, `||`, `IN`, `IF` and `COALESCE`, the arguments
//! of another registered call and the first argument of a built-in function. A later
//! operand runs only on the rows whose earlier operands have a value, as the evaluator
//! stops at the first error. A built-in function can refuse the value of one argument
//! before it reads the next, so its later arguments are left alone. Every other call stays
//! in the expression and receives one row at a time. No row is deduplicated, so a volatile
//! function is called once for every row that reaches it.

use super::ctx::{Charge, Ctx, is_memory_refusal};
use super::expr::{Expr, Func, Row, Val, ebv, eval};
use super::extensions::{
    CallbackGuard, MAX_BATCH_BYTES, MAX_BATCH_ROWS, ScalarContext, ScalarDescriptor, ScalarError,
    ScalarResult, catch_callback, term_bytes, unconfigured,
};
use super::table::{Table, VarId};
use super::value::TypeError;
use crate::error::{Error, Result};
use crate::id::Id;
use oxrdf::Term;
use spargebra::algebra::Function;
use std::sync::Arc;

/// Why a call has no result for a row.
pub(super) enum Refused {
    /// An argument failed, which is the row's expression error.
    Expression,
    /// The query fails. The caller records the error with [`Ctx::fail_extension`].
    Fatal(ScalarError),
}

impl From<ScalarError> for Refused {
    fn from(error: ScalarError) -> Self {
        Self::Fatal(error)
    }
}

impl From<Error> for Refused {
    fn from(error: Error) -> Self {
        Self::Fatal(error.into())
    }
}

impl From<TypeError> for Refused {
    fn from(_: TypeError) -> Self {
        Self::Expression
    }
}

/// The terms of one row's arguments, their batch size and the credit that holds them.
pub(super) struct Arguments<'c> {
    pub(super) terms: Vec<Term>,
    bytes: u64,
    credit: Charge<'c>,
}

pub(super) fn arguments<'c>(
    args: &[Expr],
    row: &Row<'_>,
    ctx: &'c Ctx,
) -> std::result::Result<Arguments<'c>, Refused> {
    let credit = ctx.charge(
        (args.len() * std::mem::size_of::<Term>() + std::mem::size_of::<Vec<Term>>()) as u64,
    )?;
    let mut terms = Vec::with_capacity(args.len());
    let mut bytes = 0u64;
    let mut target = credit.bytes();
    for arg in args {
        let term = match eval(arg, row, ctx)? {
            Val::Id(id) | Val::Dec(id, _) => {
                ctx.term_checked_into(id, &credit)?.ok_or(TypeError)?
            }
            Val::V(v) => {
                credit.add(super::ctx::ValueCache::entry_bytes(&v))?;
                v.to_term()
            }
        };
        let cost = term_bytes(&term)?;
        bytes = bytes.saturating_add(cost);
        if bytes > MAX_BATCH_BYTES {
            return Err(
                ScalarError::Execution("callback input exceeds batch byte ceiling".into()).into(),
            );
        }
        target = target.saturating_add(cost.saturating_sub(std::mem::size_of::<Term>() as u64));
        credit.resize(target)?;
        terms.push(term);
    }
    Ok(Arguments {
        terms,
        bytes,
        credit,
    })
}

/// One guarded [`call_batch`](super::extensions::ScalarFunction::call_batch), whose
/// output has one result per row.
pub(super) fn call(
    descriptor: &ScalarDescriptor,
    ctx: &Ctx,
    rows: &[Vec<Term>],
) -> std::result::Result<Vec<ScalarResult>, Refused> {
    let context = ScalarContext { ctx };
    let _owner = CallbackGuard::enter(ctx).map_err(|error| {
        // The refusal keeps its own error, which the caller's next check reports.
        ctx.fail_memory(&error);
        Refused::Expression
    })?;
    let results = catch_callback(|| descriptor.implementation.call_batch(&context, rows))
        .ok_or_else(|| ScalarError::Execution("callback panicked".into()))?;
    ctx.check()?;
    if results.len() != rows.len() {
        return Err(ScalarError::Execution(
            "callback output cardinality does not match input".into(),
        )
        .into());
    }
    Ok(results)
}

/// The id of a result, whose stored blank nodes must be among its own row's arguments.
pub(super) fn result_id(
    ctx: &Ctx,
    term: &Term,
    arguments: &[Term],
) -> std::result::Result<Id, Refused> {
    Ok(ctx.intern_callback_term(term, arguments)?)
}

/// One call taken out of an expression.
struct Step {
    descriptor: Arc<ScalarDescriptor>,
    args: Vec<Expr>,
    /// Variables that a row must bind to reach the call: the operands before it.
    gates: Vec<VarId>,
    /// Whether the arguments can be evaluated again after a refusal of memory.
    repeatable: bool,
    /// The variable that holds the results.
    output: VarId,
}

/// One expression with the calls that it reads from columns, in evaluation order.
struct Staged {
    steps: Vec<Step>,
    rest: Expr,
}

struct Plan {
    /// The input's columns that the expressions read, by variable.
    inputs: Vec<(VarId, usize)>,
    exprs: Vec<Staged>,
    /// The first variable that no expression of the query uses, then one per step.
    first: VarId,
    next: VarId,
}

/// Whether evaluation of `e` depends on the operator's own table, which a chunk with
/// other columns would change: `EXISTS` answers are keyed by its rows, and `BNODE(label)`
/// by a row's bindings.
fn reads_table(e: &Expr) -> bool {
    match e {
        Expr::Exists(_) => true,
        Expr::Call(Func::Builtin(Function::BNode), _) => true,
        Expr::Const(_) | Expr::Lit(..) | Expr::Var(_) | Expr::Bound(_) => false,
        Expr::Or(a, b)
        | Expr::And(a, b)
        | Expr::Eq(a, b)
        | Expr::SameTerm(a, b)
        | Expr::Cmp(a, b, _)
        | Expr::Arith(a, b, _) => reads_table(a) || reads_table(b),
        Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => reads_table(a),
        Expr::In(a, l, _) => reads_table(a) || l.iter().any(reads_table),
        Expr::If(a, b, c) => reads_table(a) || reads_table(b) || reads_table(c),
        Expr::Coalesce(l) | Expr::Call(_, l) => l.iter().any(reads_table),
    }
}

/// Whether evaluating `e` has a value on every row.
fn infallible(e: &Expr) -> bool {
    match e {
        Expr::Const(id) => !id.is_undef(),
        Expr::Lit(..) | Expr::Bound(_) => true,
        _ => false,
    }
}

impl Plan {
    /// `None` when no call of `exprs` can take a batch.
    fn new(ctx: &Ctx, t: &Table, exprs: &[&Expr]) -> Option<Plan> {
        if !ctx.calls_extensions || t.len() < 2 || exprs.iter().any(|e| reads_table(e)) {
            return None;
        }
        let first = t
            .vars
            .iter()
            .map(|&v| v as usize + 1)
            .fold(ctx.nvars(), usize::max);
        let first = VarId::try_from(first).ok()?;
        let mut plan = Plan {
            inputs: Vec::new(),
            exprs: Vec::with_capacity(exprs.len()),
            first,
            next: first,
        };
        for e in exprs {
            let mut steps = Vec::new();
            let rest = plan.hoist(e, &[], &mut steps);
            plan.exprs.push(Staged { steps, rest });
        }
        if plan.next == first {
            return None;
        }
        let mut vars = Vec::new();
        exprs.iter().for_each(|e| e.vars(&mut vars));
        vars.sort_unstable();
        vars.dedup();
        plan.inputs = vars
            .into_iter()
            // like var_map, the last column of a variable that occurs more than once
            .filter_map(|v| Some((v, t.vars.iter().rposition(|x| *x == v)?)))
            .collect();
        Some(plan)
    }

    /// `e` with the calls that can take a batch replaced by the variables of their
    /// results. An unbound variable is an expression error, as a call without a result
    /// is.
    fn hoist(&mut self, e: &Expr, gates: &[VarId], steps: &mut Vec<Step>) -> Expr {
        let mut one = |e: &Expr| Box::new(self.hoist(e, gates, steps));
        match e {
            Expr::Not(a) => Expr::Not(one(a)),
            Expr::Neg(a) => Expr::Neg(one(a)),
            Expr::Pos(a) => Expr::Pos(one(a)),
            Expr::Or(a, b) => Expr::Or(one(a), b.clone()),
            Expr::And(a, b) => Expr::And(one(a), b.clone()),
            Expr::In(a, list, set) => Expr::In(one(a), list.clone(), set.clone()),
            Expr::If(a, b, c) => Expr::If(one(a), b.clone(), c.clone()),
            Expr::Eq(a, b) => {
                let (a, b) = self.pair(a, b, gates, steps);
                Expr::Eq(a, b)
            }
            Expr::SameTerm(a, b) => {
                let (a, b) = self.pair(a, b, gates, steps);
                Expr::SameTerm(a, b)
            }
            Expr::Cmp(a, b, op) => {
                let (a, b) = self.pair(a, b, gates, steps);
                Expr::Cmp(a, b, *op)
            }
            Expr::Arith(a, b, op) => {
                let (a, b) = self.pair(a, b, gates, steps);
                Expr::Arith(a, b, *op)
            }
            Expr::Coalesce(list) => {
                let mut list = list.clone();
                if let Some(first) = list.first_mut() {
                    *first = self.hoist(first, gates, steps);
                }
                Expr::Coalesce(list)
            }
            Expr::Call(Func::Registered(descriptor), args)
                if descriptor.arity.contains(&args.len()) =>
            {
                let args = self.operands(args, gates, steps);
                if descriptor.batch_rows < 2 {
                    return Expr::Call(Func::Registered(descriptor.clone()), args);
                }
                let output = self.next;
                self.next += 1;
                steps.push(Step {
                    descriptor: descriptor.clone(),
                    repeatable: args
                        .iter()
                        .all(|arg| super::exprcache::impurity(arg).is_none()),
                    args,
                    gates: gates.to_vec(),
                    output,
                });
                Expr::Var(output)
            }
            // Every built-in function and cast evaluates its first argument before
            // anything else. It may refuse that value without reading the next argument,
            // as `SUBSTR(1, …)` does, even when the first argument is a constant.
            Expr::Call(function, args)
                if matches!(function, Func::Cast(_))
                    || matches!(function, Func::Builtin(f) if !matches!(f, Function::Custom(_))) =>
            {
                let mut args = args.clone();
                if let Some(first) = args.first_mut() {
                    *first = self.hoist(first, gates, steps);
                }
                Expr::Call(function.clone(), args)
            }
            Expr::Call(..)
            | Expr::Const(_)
            | Expr::Lit(..)
            | Expr::Var(_)
            | Expr::Bound(_)
            | Expr::Exists(_) => e.clone(),
        }
    }

    fn pair(
        &mut self,
        a: &Expr,
        b: &Expr,
        gates: &[VarId],
        steps: &mut Vec<Step>,
    ) -> (Box<Expr>, Box<Expr>) {
        let mut pair = self.operands([a, b], gates, steps).into_iter();
        let mut next = || Box::new(pair.next().expect("two operands"));
        (next(), next())
    }

    /// Operands that the evaluator reads in order, up to the first error. Calls are taken
    /// as long as whether the earlier operands fail can be read from a column.
    fn operands<'e>(
        &mut self,
        operands: impl IntoIterator<Item = &'e Expr>,
        gates: &[VarId],
        steps: &mut Vec<Step>,
    ) -> Vec<Expr> {
        let mut gates = gates.to_vec();
        let mut open = true;
        operands
            .into_iter()
            .map(|e| {
                if !open {
                    return e.clone();
                }
                let e = self.hoist(e, &gates, steps);
                match &e {
                    Expr::Var(v) => gates.push(*v),
                    e if infallible(e) => {}
                    _ => open = false,
                }
                e
            })
            .collect()
    }

    /// The bytes a chunk's own columns hold.
    fn chunk_bytes(&self, rows: usize) -> u64 {
        let columns = self.inputs.len() + (self.next - self.first) as usize;
        ((columns * std::mem::size_of::<Id>() + 1) * rows.min(MAX_BATCH_ROWS)
            + self.next as usize * std::mem::size_of::<Option<usize>>()) as u64
    }

    /// Evaluate the expressions on every row, in chunks and in row order. `done` receives
    /// each chunk, the rows that passed every expression but the last, and the last
    /// expression with its calls answered.
    fn run(
        &self,
        ctx: &Ctx,
        t: &Table,
        mut done: impl FnMut(&Chunk, &[bool], &Expr) -> Result<()>,
    ) -> Result<()> {
        let mut map = vec![None; self.next as usize];
        for (column, (v, _)) in self.inputs.iter().enumerate() {
            map[*v as usize] = Some(column);
        }
        for v in self.first..self.next {
            map[v as usize] = Some(self.inputs.len() + (v - self.first) as usize);
        }
        let mut chunk = Chunk {
            table: Table::new(Vec::new()),
            map,
        };
        let mut start = 0;
        while start < t.len() {
            let end = (start + MAX_BATCH_ROWS).min(t.len());
            let n = end - start;
            chunk.table.len = n;
            chunk.table.cols = self
                .inputs
                .iter()
                .map(|&(_, column)| t.cols[column][start..end].to_vec())
                .collect();
            chunk.table.cols.resize_with(
                chunk.table.cols.len() + (self.next - self.first) as usize,
                || vec![Id::UNDEF; n],
            );
            let mut active = vec![true; n];
            let (last, before) = self.exprs.split_last().expect("an expression");
            for staged in before {
                self.answer(ctx, &mut chunk, staged, &active)?;
                for (i, keep) in active.iter_mut().enumerate() {
                    *keep = *keep && ebv(&staged.rest, &chunk.row(i), ctx).unwrap_or(false);
                }
                ctx.check()?;
            }
            self.answer(ctx, &mut chunk, last, &active)?;
            done(&chunk, &active, &last.rest)?;
            ctx.check()?;
            start = end;
        }
        ctx.check()
    }

    fn answer(&self, ctx: &Ctx, chunk: &mut Chunk, staged: &Staged, active: &[bool]) -> Result<()> {
        for step in &staged.steps {
            let column = chunk.map[step.output as usize].expect("a step's column");
            // The results are read only through the finished column.
            let mut values = std::mem::take(&mut chunk.table.cols[column]);
            let answered = step.answer(ctx, chunk, active, &mut values);
            chunk.table.cols[column] = values;
            answered.map_err(|refused| {
                if let Refused::Fatal(error) = refused {
                    ctx.fail_extension(error.clone());
                    // An earlier failure, which the callback may have caused, comes first.
                    return ctx.check().err().unwrap_or_else(|| error.engine());
                }
                ctx.check().err().unwrap_or_else(unconfigured)
            })?;
        }
        Ok(())
    }
}

/// Some rows of the input, with the columns that the expressions read and the results of
/// the calls.
struct Chunk {
    table: Table,
    map: Vec<Option<usize>>,
}

impl Chunk {
    fn row(&self, i: usize) -> Row<'_> {
        Row {
            map: &self.map,
            table: &self.table,
            i,
            dec: None,
            exists: None,
        }
    }
}

/// The rows gathered for the next call of a step.
#[derive(Default)]
struct Pending<'c> {
    rows: Vec<usize>,
    terms: Vec<Vec<Term>>,
    credits: Vec<Charge<'c>>,
    bytes: u64,
    /// What `credits` hold.
    held: u64,
}

/// Whether gathering a row's arguments failed for want of memory, which a refused charge
/// reports in its error and not through [`Ctx::fail_memory`].
fn out_of_memory(gathered: &std::result::Result<Arguments<'_>, Refused>) -> bool {
    matches!(
        gathered,
        Err(Refused::Fatal(ScalarError::BudgetExceeded(budget)))
            if is_memory_refusal(&Error::BudgetExceeded(*budget))
    )
}

/// Whether a batch whose arguments hold `held` bytes should run now. The rest of the
/// free memory stays for its results and for evaluating the next row, neither of which
/// can be tried again once the function has run.
pub(super) fn batch_is_full(ctx: &Ctx, held: u64) -> bool {
    held > ctx.memory_room() / 8
}

impl Step {
    /// Call the function for the rows of `active` that reach it, in row order.
    fn answer(
        &self,
        ctx: &Ctx,
        chunk: &Chunk,
        active: &[bool],
        values: &mut [Id],
    ) -> std::result::Result<(), Refused> {
        let mut pending = Pending::default();
        for (i, active) in active.iter().enumerate() {
            if i.is_multiple_of(64) {
                ctx.check()?;
            }
            let row = chunk.row(i);
            if !active || self.gates.iter().any(|v| row.get(*v).is_undef()) {
                continue;
            }
            let gathered = if self.repeatable && !pending.rows.is_empty() {
                // The rows already gathered may hold the memory this row needs, so a
                // refusal counts only when none are left.
                let (gathered, refused) = ctx.optional_eval(|| arguments(&self.args, &row, ctx));
                if refused || out_of_memory(&gathered) {
                    drop(gathered);
                    self.flush(ctx, &mut pending, values)?;
                    arguments(&self.args, &row, ctx)
                } else {
                    gathered
                }
            } else {
                arguments(&self.args, &row, ctx)
            };
            let gathered = match gathered {
                Ok(gathered) => gathered,
                Err(Refused::Expression) => {
                    // The error may stand for a failure of the query.
                    ctx.check()?;
                    continue;
                }
                Err(fatal) => return Err(fatal),
            };
            if pending.bytes.saturating_add(gathered.bytes) > MAX_BATCH_BYTES {
                self.flush(ctx, &mut pending, values)?;
            }
            pending.bytes = pending.bytes.saturating_add(gathered.bytes);
            pending.held = pending.held.saturating_add(gathered.credit.bytes());
            pending.rows.push(i);
            pending.terms.push(gathered.terms);
            pending.credits.push(gathered.credit);
            if pending.rows.len() == self.descriptor.batch_rows || batch_is_full(ctx, pending.held)
            {
                self.flush(ctx, &mut pending, values)?;
            }
        }
        self.flush(ctx, &mut pending, values)
    }

    fn flush(
        &self,
        ctx: &Ctx,
        pending: &mut Pending<'_>,
        values: &mut [Id],
    ) -> std::result::Result<(), Refused> {
        if pending.rows.is_empty() {
            return Ok(());
        }
        ctx.check()?;
        let Pending {
            rows,
            terms,
            credits,
            ..
        } = std::mem::take(pending);
        let results = call(&self.descriptor, ctx, &terms)?;
        // The callback returned the whole output, so all of it is measured and charged
        // before any of it reaches the query. The first fatal result in row order is the
        // query's error.
        let output = ctx.charge(0)?;
        let mut bytes = 0u64;
        for result in &results {
            match result {
                Ok(term) => {
                    let cost = term_bytes(term)?;
                    bytes = bytes.saturating_add(cost);
                    if bytes > MAX_BATCH_BYTES {
                        return Err(ScalarError::Execution(
                            "callback output exceeds batch byte ceiling".into(),
                        )
                        .into());
                    }
                    output.add(cost)?;
                }
                Err(ScalarError::Expression) => {}
                Err(error) => return Err(error.clone().into()),
            }
        }
        for ((i, arguments), result) in rows.into_iter().zip(&terms).zip(results) {
            if let Ok(term) = result {
                values[i] = result_id(ctx, &term, arguments)?;
            }
        }
        drop(terms);
        drop(credits);
        Ok(())
    }
}

/// The value of `e` on every row, unbound on an error, when a registered call in it can
/// take batches of rows. `None` leaves the expression to per-row evaluation.
pub(super) fn column(ctx: &Ctx, t: &Table, e: &Expr) -> Result<Option<Vec<Id>>> {
    let Some(plan) = Plan::new(ctx, t, &[e]) else {
        return Ok(None);
    };
    let Ok(_chunk) = ctx.charge(plan.chunk_bytes(t.len())) else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(t.len());
    plan.run(ctx, t, |chunk, _, rest| {
        out.extend(
            (0..chunk.table.len).map(|i| {
                eval(rest, &chunk.row(i), ctx).map_or(Id::UNDEF, |value| value.into_id(ctx))
            }),
        );
        Ok(())
    })?;
    Ok(Some(out))
}

/// The rows on which every expression of `exprs` is true, when a registered call in them
/// can take batches of rows. As in per-row evaluation, an expression is evaluated only on
/// the rows that passed the ones before it.
pub(super) fn mask(ctx: &Ctx, t: &Table, exprs: &[Expr]) -> Result<Option<Vec<bool>>> {
    if !ctx.calls_extensions || exprs.is_empty() {
        return Ok(None);
    }
    let Some(plan) = Plan::new(ctx, t, &exprs.iter().collect::<Vec<_>>()) else {
        return Ok(None);
    };
    let Ok(_chunk) = ctx.charge(plan.chunk_bytes(t.len())) else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(t.len());
    plan.run(ctx, t, |chunk, active, rest| {
        out.extend(
            active
                .iter()
                .enumerate()
                .map(|(i, &active)| active && ebv(rest, &chunk.row(i), ctx).unwrap_or(false)),
        );
        Ok(())
    })?;
    Ok(Some(out))
}
