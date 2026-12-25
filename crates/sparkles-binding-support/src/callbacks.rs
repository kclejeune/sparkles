//! Query functions written in another language (spec P03 §7), as implementations of the
//! engine's registered scalar functions and aggregates.
//!
//! A binding implements [`ForeignScalar`] and [`ForeignAggregate`] over its own transport,
//! and [`scalar`] and [`aggregate`] adapt them to the registry. Both take rows in batches,
//! so a query crosses into the other language once per batch and not once per row. The
//! registry holds the callbacks, and a query holds its registry until its results close.

use oxrdf::Term;
use sparkles::sparql::extensions::{
    AggregateAccumulator, AggregateContext, AggregateDescriptor, AggregateFactory, ScalarContext,
    ScalarDescriptor, ScalarError, ScalarFunction, ScalarResult, Volatility,
};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The most characters of a foreign exception's description that a query error carries.
const MAX_DETAIL: usize = 256;

/// A failure of the callback itself, such as an exception, which ends the query. The text
/// is shown to whoever ran the query, so a binding puts the kind of the failure in it and
/// keeps values out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackFailure(String);

impl CallbackFailure {
    /// `detail` in at most 256 characters, without control characters.
    pub fn new(detail: &str) -> Self {
        Self(
            detail
                .chars()
                .take(MAX_DETAIL)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect(),
        )
    }
}

impl From<CallbackFailure> for ScalarError {
    fn from(failure: CallbackFailure) -> Self {
        ScalarError::Execution(failure.0)
    }
}

/// A scalar function in another language.
pub trait ForeignScalar: Send + Sync + 'static {
    /// One crossing for `rows`, which are in input order. The answer has one entry per
    /// row, in the same order, and `None` is an expression error. Calls may come from
    /// several threads at once.
    fn call(
        &self,
        context: &ScalarContext<'_>,
        rows: &[Vec<Term>],
    ) -> Result<Vec<Option<Term>>, ScalarError>;
}

struct Scalar<F>(F);

impl<F: ForeignScalar> ScalarFunction for Scalar<F> {
    fn call(&self, context: &ScalarContext<'_>, arguments: &[Term]) -> ScalarResult {
        self.call_batch(context, &[arguments.to_vec()])
            .pop()
            .unwrap_or(Err(ScalarError::Expression))
    }

    fn call_batch(&self, context: &ScalarContext<'_>, rows: &[Vec<Term>]) -> Vec<ScalarResult> {
        match self.0.call(context, rows) {
            // The engine refuses an answer of another length.
            Ok(values) => values
                .into_iter()
                .map(|value| value.ok_or(ScalarError::Expression))
                .collect(),
            // The failure of a crossing is every row's, and the first one ends the query.
            Err(error) => rows.iter().map(|_| Err(error.clone())).collect(),
        }
    }
}

/// The registry entry of a scalar function in another language.
pub fn scalar(
    iri: &str,
    arity: RangeInclusive<usize>,
    volatility: Volatility,
    function: impl ForeignScalar,
) -> sparkles::Result<ScalarDescriptor> {
    let mut descriptor = ScalarDescriptor::new(iri, arity, Scalar(function))?;
    descriptor.volatility = volatility;
    Ok(descriptor)
}

/// What a group's accumulator answers.
#[derive(Clone, Debug, PartialEq)]
pub enum Accumulated {
    /// It took the rows, and more may follow.
    More,
    /// An expression error, which makes the group's value unbound. The other side has
    /// released the group.
    Expression,
    /// The group's value. The other side has released the group.
    Value(Term),
}

/// An aggregate in another language. Its accumulators live on the other side and are named
/// by a number that no other group of the process has.
pub trait ForeignAggregate: Send + Sync + 'static {
    /// Rows in the form that crosses, without a borrow of the terms.
    type Batch: Send + 'static;

    /// The form of `rows` that crosses, and its bytes.
    fn encode(&self, rows: &mut dyn ExactSizeIterator<Item = &[Term]>) -> (Self::Batch, u64);

    /// One crossing that adds `rows` to `group`, which the first call for a group creates,
    /// and with `finish` also takes its value. `rows` is absent for an empty group.
    fn accumulate(
        &self,
        context: &AggregateContext<'_>,
        group: u64,
        rows: Option<Self::Batch>,
        finish: bool,
    ) -> Result<Accumulated, ScalarError>;

    /// Release a group that ends without a value. An execution error ends the query when
    /// only the group failed, and is ignored when the query is already failing. The other
    /// side has forgotten the group whatever the outcome.
    fn discard(&self, group: u64) -> Result<(), ScalarError>;
}

struct Aggregate<F>(Arc<F>);

impl<F: ForeignAggregate> AggregateFactory for Aggregate<F> {
    fn create(
        &self,
        _: &AggregateContext<'_>,
    ) -> Result<Box<dyn AggregateAccumulator>, ScalarError> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Ok(Box::new(Accumulator {
            foreign: self.0.clone(),
            group: NEXT.fetch_add(1, Ordering::Relaxed),
            held: None,
            retained: 0,
            live: false,
        }))
    }
}

/// One group. It holds the newest batch until the next one or the end of the group, so the
/// last batch crosses together with the request for the value. A group of at most one batch
/// then takes one crossing.
struct Accumulator<F: ForeignAggregate> {
    foreign: Arc<F>,
    group: u64,
    held: Option<F::Batch>,
    /// The bytes charged for `held`, which is the largest batch so far.
    retained: u64,
    /// Whether the other side has the group.
    live: bool,
}

impl<F: ForeignAggregate> Accumulator<F> {
    fn cross(
        &mut self,
        context: &AggregateContext<'_>,
        rows: Option<F::Batch>,
        finish: bool,
    ) -> Result<Accumulated, ScalarError> {
        // A crossing that fails may have created the group.
        self.live = true;
        let answer = self.foreign.accumulate(context, self.group, rows, finish)?;
        if answer != Accumulated::More {
            self.live = false;
        }
        Ok(answer)
    }

    /// Hand over the rows it holds, if any, when more of the group or its end follows.
    fn deliver(&mut self, context: &AggregateContext<'_>) -> Result<(), ScalarError> {
        let Some(held) = self.held.take() else {
            return Ok(());
        };
        match self.cross(context, Some(held), false)? {
            Accumulated::More => Ok(()),
            Accumulated::Expression => Err(ScalarError::Expression),
            Accumulated::Value(_) => Err(early_value()),
        }
    }

    fn hold<'r>(
        &mut self,
        context: &AggregateContext<'_>,
        mut rows: impl ExactSizeIterator<Item = &'r [Term]>,
    ) -> Result<(), ScalarError> {
        self.deliver(context)?;
        let (batch, bytes) = self.foreign.encode(&mut rows);
        if bytes > self.retained {
            context.retain(bytes - self.retained)?;
            self.retained = bytes;
        }
        self.held = Some(batch);
        Ok(())
    }
}

fn early_value() -> ScalarError {
    CallbackFailure::new("the aggregate callback returned a value before the end of its group")
        .into()
}

impl<F: ForeignAggregate> AggregateAccumulator for Accumulator<F> {
    fn add(&mut self, context: &AggregateContext<'_>, argument: &Term) -> Result<(), ScalarError> {
        self.add_batch(context, std::slice::from_ref(argument))
    }

    fn add_row(
        &mut self,
        context: &AggregateContext<'_>,
        arguments: &[Term],
    ) -> Result<(), ScalarError> {
        self.hold(context, std::iter::once(arguments))
    }

    fn add_batch(
        &mut self,
        context: &AggregateContext<'_>,
        arguments: &[Term],
    ) -> Result<(), ScalarError> {
        self.hold(context, arguments.iter().map(std::slice::from_ref))
    }

    fn add_rows(
        &mut self,
        context: &AggregateContext<'_>,
        rows: &[Vec<Term>],
    ) -> Result<(), ScalarError> {
        self.hold(context, rows.iter().map(Vec::as_slice))
    }

    fn settle(&mut self, context: &AggregateContext<'_>) -> Result<(), ScalarError> {
        self.deliver(context)?;
        // The query goes on, so a failure to release the group must reach it, which a
        // destructor cannot report.
        if std::mem::take(&mut self.live) {
            self.foreign.discard(self.group)?;
        }
        Ok(())
    }

    fn finish(&mut self, context: &AggregateContext<'_>) -> ScalarResult {
        let held = self.held.take();
        match self.cross(context, held, true)? {
            Accumulated::Value(term) => Ok(term),
            Accumulated::Expression => Err(ScalarError::Expression),
            Accumulated::More => Err(CallbackFailure::new(
                "the aggregate callback returned no value at the end of its group",
            )
            .into()),
        }
    }
}

impl<F: ForeignAggregate> Drop for Accumulator<F> {
    fn drop(&mut self) {
        if self.live {
            // The query is failing already, so its own error is the one to report.
            let _ = self.foreign.discard(self.group);
        }
    }
}

/// The registry entry of an aggregate in another language.
pub fn aggregate(
    iri: &str,
    arity: usize,
    volatility: Volatility,
    function: impl ForeignAggregate,
) -> sparkles::Result<AggregateDescriptor> {
    let mut descriptor = AggregateDescriptor::new(iri, arity, Aggregate(Arc::new(function)))?;
    descriptor.volatility = volatility;
    Ok(descriptor)
}

#[cfg(test)]
mod tests;
