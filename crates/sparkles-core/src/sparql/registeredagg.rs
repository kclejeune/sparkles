//! Registered, sequential per-group aggregates. Every application lifecycle call
//! runs inside the same guarded boundary as application scalar calls.

use super::ctx::{Charge, Ctx};
use super::expr::{Row, eval};
use super::extensions::{
    AggregateAccumulator, AggregateContext, CallbackGuard, MAX_BATCH_BYTES, MAX_BATCH_ROWS,
    ScalarContext, ScalarError, catch_callback, term_bytes,
};
use super::plan::{Agg, RegisteredAgg};
use super::table::Table;
use crate::error::{Error, Result};
use crate::id::Id;
use oxrdf::Term;
use rustc_hash::FxHashSet;

fn dispatch<T>(
    ctx: &Ctx,
    call: impl FnOnce() -> std::result::Result<T, ScalarError>,
) -> Result<Option<T>> {
    ctx.check().inspect_err(|error| {
        ctx.fail_extension(ScalarError::from_engine(error));
    })?;
    let _owner = CallbackGuard::enter(ctx)?;
    let result = catch_callback(call)
        .unwrap_or_else(|| Err(ScalarError::Execution("aggregate callback panicked".into())));
    if let Err(error) = &result {
        ctx.fail_extension(error.clone());
    }
    // A callback cannot turn cancellation, a budget failure or forbidden nested
    // operations into a successful aggregate by catching their errors itself.
    ctx.check().inspect_err(|error| {
        ctx.fail_extension(ScalarError::from_engine(error));
    })?;
    match result {
        Ok(value) => Ok(Some(value)),
        Err(ScalarError::Expression) => Ok(None),
        Err(error) => Err(error.engine()),
    }
}

struct OwnedAccumulator<'a> {
    ctx: &'a Ctx,
    inner: Option<Box<dyn AggregateAccumulator>>,
    retained: Charge<'a>,
}

impl Drop for OwnedAccumulator<'_> {
    fn drop(&mut self) {
        // Drop must run even when check() already fails. It must also remain
        // guarded: application destructors may otherwise reenter the writer.
        CallbackGuard::drop_owned(
            self.ctx,
            self.inner.take(),
            "aggregate accumulator destructor panicked",
        );
    }
}

/// Stored blank nodes returned by finalization may refer to any argument received
/// by this group. Keep only the unique received nodes, not all input RDF values.
fn remember_blank_nodes(
    ctx: &Ctx,
    term: &Term,
    remembered: &mut FxHashSet<Term>,
    charge: &Charge<'_>,
) -> Result<()> {
    match term {
        Term::BlankNode(_) => {
            if !remembered.contains(term) {
                charge.add(term_bytes(term).map_err(|e| e.engine())?.saturating_add(32))?;
                remembered.insert(term.clone());
            }
        }
        Term::Triple(t) => {
            remember_blank_nodes(ctx, &t.subject.clone().into(), remembered, charge)?;
            remember_blank_nodes(ctx, &t.object, remembered, charge)?;
        }
        Term::Literal(l) if super::cdt::may_name_bnodes(l) => {
            let mut error = None;
            let _parsed = super::cdt::callback_relabel_term(ctx, term, &mut |label| {
                if error.is_none() {
                    let term = Term::BlankNode(oxrdf::BlankNode::new_unchecked(label));
                    error = remember_blank_nodes(ctx, &term, remembered, charge).err();
                }
                label.to_owned()
            })?;
            if let Some(error) = error {
                return Err(error);
            }
        }
        _ => {}
    }
    Ok(())
}

/// The argument rows gathered for the next call of a group's accumulator, with the
/// credit that holds their decoded terms.
struct Batch<'a> {
    ctx: &'a Ctx,
    unary: bool,
    terms: Vec<Term>,
    rows: Vec<Vec<Term>>,
    bytes: u64,
    credits: Vec<Charge<'a>>,
    /// What `credits` hold.
    held: u64,
}

impl<'a> Batch<'a> {
    fn new(ctx: &'a Ctx, unary: bool) -> Self {
        Self {
            ctx,
            unary,
            terms: Vec::new(),
            rows: Vec::new(),
            bytes: 0,
            credits: Vec::new(),
            held: 0,
        }
    }

    fn len(&self) -> usize {
        self.credits.len()
    }

    fn is_empty(&self) -> bool {
        self.credits.is_empty()
    }

    fn clear(&mut self) {
        self.terms.clear();
        self.rows.clear();
        self.credits.clear();
        self.bytes = 0;
        self.held = 0;
    }

    /// One row's terms, their batch size and their credit, or `None` when an argument has
    /// no term.
    fn decode(&self, ids: &[Id]) -> Result<Option<(Vec<Term>, u64, Charge<'a>)>> {
        let ctx = self.ctx;
        let slots = std::mem::size_of_val(ids) + std::mem::size_of::<[Vec<Term>; 2]>();
        let credit = ctx.charge(slots as u64)?;
        let mut terms = Vec::with_capacity(ids.len());
        let mut bytes = 0u64;
        for &id in ids {
            let decode = ctx.charge(0)?;
            let Some(term) = ctx.term_checked_into(id, &decode)? else {
                return Ok(None);
            };
            let cost = term_bytes(&term).map_err(|error| {
                ctx.fail_extension(error.clone());
                error.engine()
            })?;
            credit.add(cost)?;
            bytes = bytes.saturating_add(cost);
            if bytes > MAX_BATCH_BYTES {
                let error =
                    ScalarError::Execution("callback input exceeds batch byte ceiling".into());
                ctx.fail_extension(error.clone());
                return Err(error.engine());
            }
            terms.push(term);
        }
        Ok(Some((terms, bytes, credit)))
    }

    fn push(&mut self, mut terms: Vec<Term>, bytes: u64, credit: Charge<'a>) {
        if self.unary {
            self.terms.extend(terms.pop());
        } else {
            self.rows.push(terms);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.held = self.held.saturating_add(credit.bytes());
        self.credits.push(credit);
    }

    /// Hand the gathered rows to the accumulator, in input order. `false` when it
    /// reported an expression error, which makes the group's value unbound.
    fn flush(&mut self, owned: &mut OwnedAccumulator<'a>) -> Result<bool> {
        if self.is_empty() {
            return Ok(true);
        }
        let ctx = self.ctx;
        let context = AggregateContext {
            scalar: ScalarContext { ctx },
            retained: &owned.retained,
        };
        let accumulator = owned.inner.as_mut().expect("the group's accumulator");
        let added = dispatch(ctx, || {
            if self.unary {
                accumulator.add_batch(&context, &self.terms)
            } else {
                accumulator.add_rows(&context, &self.rows)
            }
        })?;
        self.clear();
        Ok(added.is_some())
    }

    /// End a group at a row whose arguments failed. The rows before it had already
    /// reached the accumulator, so it receives them, and an accumulator that defers its
    /// work finishes it, because a fatal error of either still ends the query.
    fn settle(&mut self, owned: &mut OwnedAccumulator<'a>) -> Result<()> {
        if !self.flush(owned)? {
            return Ok(());
        }
        let context = AggregateContext {
            scalar: ScalarContext { ctx: self.ctx },
            retained: &owned.retained,
        };
        let accumulator = owned.inner.as_mut().expect("the group's accumulator");
        dispatch(self.ctx, || accumulator.settle(&context))?;
        Ok(())
    }
}

pub(super) fn aggregate(
    ctx: &Ctx,
    table: &Table,
    map: &[Option<usize>],
    rows: &[u32],
    agg: &Agg,
    registered: &RegisteredAgg,
) -> Result<Id> {
    let result = aggregate_inner(ctx, table, map, rows, agg, registered);
    if let Err(error) = &result {
        ctx.fail_extension(ScalarError::from_engine(error));
    }
    result
}

fn aggregate_inner(
    ctx: &Ctx,
    table: &Table,
    map: &[Option<usize>],
    rows: &[u32],
    agg: &Agg,
    registered: &RegisteredAgg,
) -> Result<Id> {
    let mut owned = OwnedAccumulator {
        ctx,
        inner: None,
        retained: ctx.charge(128)?,
    };
    let context = AggregateContext {
        scalar: ScalarContext { ctx },
        retained: &owned.retained,
    };
    // Install returned application state into the guarded owner before the
    // post-call cancellation/fatal check. Otherwise rejecting a successful
    // factory result could drop its box outside the destructor panic boundary.
    dispatch(ctx, || {
        owned.inner = Some(registered.descriptor.implementation.create(&context)?);
        Ok(())
    })?;
    if owned.inner.is_none() {
        drop(owned);
        ctx.check()?;
        return Ok(Id::UNDEF);
    }
    // A call with one argument keeps the single-term batch interface.
    let (args, unary) = match (&registered.args, &agg.expr) {
        (Some(args), _) => (args.as_slice(), false),
        (None, Some(expr)) => (std::slice::from_ref(expr), true),
        (None, None) => unreachable!("registered aggregate has one expression"),
    };
    let distinct_charge = ctx.charge(0)?;
    let blank_charge = ctx.charge(0)?;
    let mut seen: FxHashSet<Box<[Id]>> = FxHashSet::default();
    let mut blanks = FxHashSet::default();
    let mut domain_error = false;
    let mut batch = Batch::new(ctx, unary);
    let mut ids = Vec::with_capacity(args.len());
    for &i in rows {
        ctx.check()?;
        let row = Row {
            table,
            i: i as usize,
            map,
            dec: None,
            exists: None,
        };
        ids.clear();
        let mut failed = false;
        for expr in args {
            let value = eval(expr, &row, ctx);
            // eval's TypeError also represents a sticky fatal callback error. Check
            // it before following the ordinary aggregate expression-error rules.
            ctx.check()?;
            // The arguments after a failed one are not evaluated, as in a scalar call.
            let Ok(value) = value else {
                failed = true;
                break;
            };
            // Continue evaluating every row's arguments after a domain error,
            // preserving scalar callback observability, but retain/decode no unused
            // values or DISTINCT state for a result that is already unbound.
            if !domain_error {
                ids.push(value.into_id(ctx));
            }
        }
        if failed && !domain_error {
            domain_error = true;
            batch.settle(&mut owned)?;
        }
        if domain_error {
            continue;
        }
        if agg.distinct {
            if seen.contains(ids.as_slice()) {
                continue;
            }
            distinct_charge.add(32 + 8 * ids.len() as u64)?;
            seen.insert(ids.as_slice().into());
        }
        let decoded = match batch.decode(&ids) {
            // The terms already gathered may hold the memory this row needs.
            Err(Error::BudgetExceeded(_)) if !batch.is_empty() => {
                if !batch.flush(&mut owned)? {
                    domain_error = true;
                    continue;
                }
                batch.decode(&ids)?
            }
            decoded => decoded?,
        };
        let Some((terms, bytes, credit)) = decoded else {
            domain_error = true;
            batch.settle(&mut owned)?;
            continue;
        };
        for term in &terms {
            remember_blank_nodes(ctx, term, &mut blanks, &blank_charge)?;
        }
        if batch.bytes.saturating_add(bytes) > MAX_BATCH_BYTES && !batch.flush(&mut owned)? {
            domain_error = true;
            continue;
        }
        batch.push(terms, bytes, credit);
        if (batch.len() == MAX_BATCH_ROWS || super::registeredcall::batch_is_full(ctx, batch.held))
            && !batch.flush(&mut owned)?
        {
            domain_error = true;
        }
    }
    if !domain_error && !batch.flush(&mut owned)? {
        domain_error = true;
    }
    drop(batch);
    let output = if domain_error {
        None
    } else {
        let context = AggregateContext {
            scalar: ScalarContext { ctx },
            retained: &owned.retained,
        };
        let accumulator = owned.inner.as_mut().unwrap();
        dispatch(ctx, || accumulator.finish(&context))?
    };
    // A failing destructor is fatal before a result is returned or admitted to
    // the parent table, including if finalization returned an expression error.
    drop(owned);
    ctx.check()?;
    let Some(term) = output else {
        return Ok(Id::UNDEF);
    };
    let bytes = term_bytes(&term).map_err(|error| {
        ctx.fail_extension(error.clone());
        error.engine()
    })?;
    let _output = ctx.charge(bytes)?;
    let _arguments = ctx.charge(
        (blanks.len() * std::mem::size_of::<Term>() + std::mem::size_of::<Vec<Term>>()) as u64,
    )?;
    let arguments: Vec<_> = blanks.into_iter().collect();
    ctx.intern_callback_term(&term, &arguments)
}
