//! Immutable, per-query application scalar functions and group aggregates.
//!
//! Both contracts take batches of rows. A scalar call that a BIND, a projection, a FILTER,
//! a grouping key or a built-in aggregate evaluates for every row receives up to
//! [`MAX_BATCH_ROWS`] of them at once (`registeredcall`), and an accumulator receives the
//! rows of its group in the same way. Partial groups are never merged.

use super::ctx::{Charge, Ctx};
use crate::error::{Budget, Error, Result};
use oxrdf::{NamedNode, Term};
use rustc_hash::FxHashMap;
use spargebra::algebra::{
    AggregateExpression, AggregateFunction, Expression, Function, GraphPattern,
};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub(crate) type Failure = Arc<parking_lot::Mutex<Option<ScalarError>>>;

/// A write transaction that a call into application code runs under.
#[derive(Clone)]
pub(crate) struct CapturedWriter {
    pub(crate) family: uuid::Uuid,
    pub(crate) failure: Failure,
    /// [`Store::writer_callbacks`](crate::store::Store::writer_callbacks) of its store
    callbacks: Arc<AtomicUsize>,
}

/// Marks the stores whose write transaction waits for application code, while it lives.
/// The code may wait in turn for a thread of its own that asks for the same writer lock,
/// where no thread-local guard shows, so a wait for the lock ends with a refusal.
pub(super) struct WaitingWriters<'a>(&'a [CapturedWriter]);

impl<'a> WaitingWriters<'a> {
    pub(super) fn enter(ctx: &'a Ctx) -> Self {
        for writer in &ctx.extension_writers {
            writer.callbacks.fetch_add(1, Ordering::SeqCst);
        }
        Self(&ctx.extension_writers)
    }
}

impl Drop for WaitingWriters<'_> {
    fn drop(&mut self) {
        for writer in self.0 {
            writer.callbacks.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[derive(Clone)]
struct CallbackFrame {
    families: Vec<uuid::Uuid>,
    failure: Failure,
    writers: Vec<CapturedWriter>,
    ancestors: Vec<Failure>,
}

type CallbackStack = RefCell<Vec<CallbackFrame>>;
struct WriterFrame {
    token: u64,
    family: uuid::Uuid,
    store: usize,
    failure: Failure,
    callbacks: Arc<AtomicUsize>,
}

type WriterStack = RefCell<Vec<WriterFrame>>;

// These data keys stay accessible after the cleanup sentinel has been destroyed.
const _: () = assert!(!std::mem::needs_drop::<ManuallyDrop<CallbackStack>>());
const _: () = assert!(!std::mem::needs_drop::<ManuallyDrop<WriterStack>>());

thread_local! {
    static CALLBACKS: ManuallyDrop<CallbackStack> = const { ManuallyDrop::new(RefCell::new(Vec::new())) };
    static WRITERS: ManuallyDrop<WriterStack> = const { ManuallyDrop::new(RefCell::new(Vec::new())) };
    static TEARING_DOWN: Cell<bool> = const { Cell::new(false) };
    static CLEANUP: TrackingCleanup = const { TrackingCleanup };
}

struct TrackingCleanup;

impl Drop for TrackingCleanup {
    fn drop(&mut self) {
        TEARING_DOWN.with(|state| state.set(true));
        // An earlier thread-local owner may still hold a writer or invoke a
        // callback. Keep active entries until their guards release them.
        CALLBACKS.with(|stack| release_idle(stack));
        WRITERS.with(|stack| release_idle(stack));
    }
}

fn release_idle<T>(stack: &RefCell<Vec<T>>) {
    let allocation = {
        let mut entries = stack.borrow_mut();
        entries.is_empty().then(|| std::mem::take(&mut *entries))
    };
    drop(allocation);
}

fn release_during_teardown<T>(stack: &RefCell<Vec<T>>) {
    if TEARING_DOWN.with(Cell::get) {
        release_idle(stack);
    }
}

fn register_cleanup() {
    if CLEANUP.try_with(|_| ()).is_err() {
        // Only sentinel registration may fail. The data keys and every family
        // check remain available; teardown has already marked their cleanup mode.
        debug_assert!(TEARING_DOWN.with(Cell::get));
    }
}

fn with_callbacks<R>(f: impl FnOnce(&CallbackStack) -> R) -> R {
    register_cleanup();
    CALLBACKS.with(|stack| f(stack))
}

fn with_writers<R>(f: impl FnOnce(&WriterStack) -> R) -> R {
    register_cleanup();
    WRITERS.with(|stack| f(stack))
}

pub(crate) struct WriterOwner {
    token: u64,
    failure: Failure,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl WriterOwner {
    pub(crate) fn check(&self) -> Result<()> {
        match self.failure.lock().as_ref() {
            Some(failure) => Err(failure.engine()),
            None => Ok(()),
        }
    }

    /// Record a fatal error directly on this transaction's own owner latch,
    /// without affecting any other open writer (such as a sibling branch
    /// sharing the same dataset UUID).
    pub(crate) fn abort(&self, error: &Error) {
        let mut slot = self.failure.lock();
        if slot.is_none() {
            *slot = Some(ScalarError::from_engine(error));
        }
    }

    pub(crate) fn enter(store: &crate::store::Store) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        let failure: Failure = Default::default();
        with_writers(|w| {
            w.borrow_mut().push(WriterFrame {
                token,
                family: store.owner_dataset_id(),
                store: store as *const _ as usize,
                failure: failure.clone(),
                callbacks: store.writer_callbacks().clone(),
            })
        });
        Self {
            token,
            failure,
            _thread: std::marker::PhantomData,
        }
    }
}

impl Drop for WriterOwner {
    fn drop(&mut self) {
        with_writers(|w| {
            w.borrow_mut().retain(|frame| frame.token != self.token);
            release_during_teardown(w);
        });
    }
}

/// The exact opening whose non-Send WriteTxn is alive on this thread. Its borrow
/// keeps the Store at this address until WriterOwner drops, including on unwind.
/// Addresses are compared only, never dereferenced. A family UUID alone would
/// conflate sibling branches and independent openings of a copied dataset.
pub(crate) fn owns_writer(store: &crate::store::Store) -> bool {
    with_writers(|w| {
        w.borrow()
            .iter()
            .any(|frame| frame.store == store as *const _ as usize)
    })
}

/// Whether an open writer or a running callback is recorded on this thread, which a query
/// on another thread would not find.
pub(crate) fn tracks_thread() -> bool {
    with_callbacks(|c| !c.borrow().is_empty()) || with_writers(|w| !w.borrow().is_empty())
}

pub(crate) fn captured_writers() -> Vec<CapturedWriter> {
    let mut writers: Vec<_> = with_writers(|w| {
        w.borrow()
            .iter()
            .map(|frame| CapturedWriter {
                family: frame.family,
                failure: frame.failure.clone(),
                callbacks: frame.callbacks.clone(),
            })
            .collect()
    });
    with_callbacks(|c| {
        for frame in c.borrow().iter() {
            for writer in &frame.writers {
                if !writers
                    .iter()
                    .any(|known| Arc::ptr_eq(&known.failure, &writer.failure))
                {
                    writers.push(writer.clone());
                }
            }
        }
    });
    writers
}

pub(crate) fn captured_families(family: uuid::Uuid) -> Vec<uuid::Uuid> {
    let mut families = vec![family];
    with_writers(|w| families.extend(w.borrow().iter().map(|frame| frame.family)));
    with_callbacks(|c| {
        for frame in c.borrow().iter() {
            families.extend(&frame.families);
        }
    });
    families.sort_unstable();
    families.dedup();
    families
}

pub(crate) fn captured_ancestors() -> Vec<Failure> {
    let mut failures = Vec::new();
    with_callbacks(|c| {
        for frame in c.borrow().iter() {
            for failure in std::iter::once(&frame.failure).chain(&frame.ancestors) {
                if !failures.iter().any(|known| Arc::ptr_eq(known, failure)) {
                    failures.push(failure.clone());
                }
            }
        }
    });
    failures
}

/// Installed on the actual callback thread, including rayon workers. A nested query
/// on another family keeps both owner tokens until the corresponding calls return.
pub(crate) struct CallbackGuard;

impl CallbackGuard {
    /// The guard of a call from `ctx`, or an error when `ctx` was not configured for the
    /// extensions its query calls. A rewrite that adds a call after configuration is a
    /// defect, and it fails the query instead of the process.
    pub(crate) fn enter(ctx: &Ctx) -> Result<Self> {
        let failure = match &ctx.extension_failure {
            Some(failure) => failure.clone(),
            _ => return Err(unconfigured()),
        };
        with_callbacks(|s| {
            s.borrow_mut().push(CallbackFrame {
                families: ctx.extension_families.clone(),
                failure,
                writers: ctx.extension_writers.clone(),
                ancestors: ctx.extension_ancestors.clone(),
            })
        });
        Ok(Self)
    }

    /// Drops `inner`, an application value, under the guard of `ctx` and without letting
    /// its destructor unwind. A panic in the destructor is reported through `failed`.
    /// Without a configured context, which no opened value has, it is dropped unguarded.
    pub(crate) fn drop_owned<T>(ctx: &Ctx, inner: Option<T>, failed: &str) {
        let Some(inner) = inner else {
            return;
        };
        let _owner = Self::enter(ctx).ok();
        if catch_callback(|| drop(inner)).is_none() {
            ctx.fail_extension(ScalarError::Execution(failed.into()));
        }
    }
}

/// Runs application code and returns `None` when it panicked. Neither the panic nor one
/// from the destructor of its payload leaves this function. The caller holds the
/// `CallbackGuard`, if the context has one.
pub(crate) fn catch_callback<T>(call: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)) {
        Ok(value) => Some(value),
        Err(payload) => {
            // The messages of `panic!` are freed. The destructor of any other payload
            // is application code that could unwind again, so the payload is leaked.
            if !payload.is::<&'static str>() && !payload.is::<String>() {
                std::mem::forget(payload);
            }
            None
        }
    }
}

const UNCONFIGURED_CALLBACK: &str =
    "a registered extension was reached outside the calls its query configured";

/// The error of a registered extension reached from a query context that was not
/// configured to call it.
pub(crate) fn unconfigured() -> Error {
    Error::invalid(UNCONFIGURED_CALLBACK)
}

pub(super) fn is_unconfigured(error: &Error) -> bool {
    matches!(error, Error::Invalid(message) if message == UNCONFIGURED_CALLBACK)
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        with_callbacks(|s| {
            let frame = s.borrow_mut().pop();
            release_during_teardown(s);
            drop(frame);
        });
    }
}

pub(crate) fn check_family(dataset: uuid::Uuid) -> Result<()> {
    with_callbacks(|s| {
        let owners = s.borrow();
        let mut forbidden = false;
        for frame in owners
            .iter()
            .filter(|frame| frame.families.contains(&dataset))
        {
            forbidden = true;
            let error = ScalarError::Execution(
                "nested operation on the callback's dataset family is forbidden".into(),
            );
            frame.failure.lock().get_or_insert(error.clone());
            for ancestor in &frame.ancestors {
                ancestor.lock().get_or_insert(error.clone());
            }
            for writer in frame.writers.iter().filter(|w| w.family == dataset) {
                writer.failure.lock().get_or_insert(error.clone());
            }
        }
        if forbidden {
            Err(Error::invalid(
                "nested operation on the callback's dataset family is forbidden",
            ))
        } else {
            Ok(())
        }
    })
}

/// Refuse an operation on `dataset` that a registered callback on this thread starts and
/// that another thread will run, where the callback's own guard is not installed. As for
/// any nested operation, the query fails even if the callback hides the refusal.
#[doc(hidden)]
pub fn check_dispatch(dataset: uuid::Uuid) -> Result<()> {
    check_family(dataset)
}

struct ReentrantOperation;

pub(crate) fn assert_family(dataset: uuid::Uuid) {
    if check_family(dataset).is_err() {
        // Existing infallible storage APIs retain their signatures. This private
        // payload is caught by the callback boundary and skips the panic hook.
        std::panic::resume_unwind(Box::new(ReentrantOperation));
    }
}

pub const MAX_ARGUMENTS: usize = 128;
pub const MAX_BATCH_ROWS: usize = 1024;
pub const MAX_BATCH_BYTES: u64 = 1 << 20;

pub(crate) fn term_bytes(t: &Term) -> std::result::Result<u64, ScalarError> {
    use oxrdf::TermRef;
    let mut pending = vec![(t.as_ref(), 0)];
    let mut bytes = 0u64;
    while let Some((term, depth)) = pending.pop() {
        if depth > 128 {
            return Err(ScalarError::Execution(
                "callback RDF term exceeds nesting ceiling".into(),
            ));
        }
        bytes = bytes.saturating_add(64);
        let payload = match term {
            TermRef::NamedNode(n) => {
                NamedNode::new(n.as_str()).map_err(|_| {
                    ScalarError::Execution("callback returned an invalid IRI".into())
                })?;
                n.as_str().len()
            }
            TermRef::BlankNode(b) => {
                oxrdf::BlankNode::new(b.as_str()).map_err(|_| {
                    ScalarError::Execution("callback returned an invalid blank node label".into())
                })?;
                b.as_str().len()
            }
            TermRef::Literal(l) => {
                NamedNode::new(l.datatype().as_str()).map_err(|_| {
                    ScalarError::Execution("callback returned an invalid datatype IRI".into())
                })?;
                if let Some(language) = l.language() {
                    oxrdf::Literal::new_language_tagged_literal("", language).map_err(|_| {
                        ScalarError::Execution("callback returned an invalid language tag".into())
                    })?;
                }
                l.value()
                    .len()
                    .saturating_add(l.datatype().as_str().len())
                    .saturating_add(l.language().map_or(0, str::len))
            }
            TermRef::Triple(t) => {
                pending.push((t.subject.as_ref().into(), depth + 1));
                pending.push((t.predicate.as_ref().into(), depth + 1));
                pending.push((t.object.as_ref(), depth + 1));
                0
            }
        };
        bytes = bytes.saturating_add(payload as u64);
        if bytes > MAX_BATCH_BYTES {
            return Err(ScalarError::Execution(
                "callback RDF term exceeds batch byte ceiling".into(),
            ));
        }
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Volatility {
    Immutable,
    Stable,
    #[default]
    Volatile,
}

/// A domain error is a SPARQL expression error. All other variants abort execution.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ScalarError {
    #[error("application function expression error")]
    Expression,
    #[error("application function execution error: {0}")]
    Execution(String),
    #[error("query cancelled")]
    Cancelled,
    #[error("query timed out")]
    Timeout,
    #[error("{0}")]
    BudgetExceeded(Budget),
}

impl ScalarError {
    pub(crate) fn bounded(self) -> Self {
        match self {
            Self::Execution(message) => Self::Execution(bounded(&message)),
            other => other,
        }
    }

    pub(crate) fn from_engine(e: &Error) -> Self {
        match e {
            Error::Cancelled => Self::Cancelled,
            Error::Timeout => Self::Timeout,
            Error::BudgetExceeded(b) => Self::BudgetExceeded(*b),
            _ => Self::Execution(bounded(&e.to_string())),
        }
    }

    pub(crate) fn engine(&self) -> Error {
        match self {
            Self::Cancelled => Error::Cancelled,
            Self::Timeout => Error::Timeout,
            Self::BudgetExceeded(b) => Error::BudgetExceeded(*b),
            Self::Expression => Error::invalid("application function expression error"),
            Self::Execution(s) => Error::invalid(format!(
                "application function execution error: {}",
                bounded(s)
            )),
        }
    }
}

impl From<Error> for ScalarError {
    fn from(e: Error) -> Self {
        match e {
            Error::Cancelled => Self::Cancelled,
            Error::Timeout => Self::Timeout,
            Error::BudgetExceeded(b) => Self::BudgetExceeded(b),
            _ => Self::Execution(bounded(&e.to_string())),
        }
    }
}

fn bounded(s: &str) -> String {
    s.chars().take(512).collect()
}

pub type ScalarResult = std::result::Result<Term, ScalarError>;

/// Read-only query context. It exposes neither storage nor a nested query executor.
pub struct ScalarContext<'a> {
    pub(crate) ctx: &'a Ctx,
}

impl ScalarContext<'_> {
    pub fn timestamp(&self) -> oxsdatatypes::DateTime {
        self.ctx.now()
    }

    /// Cancellation, deadline and prior execution failures remain fatal even if the
    /// callback catches this error and returns an RDF term.
    pub fn check(&self) -> std::result::Result<(), ScalarError> {
        self.ctx.check().map_err(|e| {
            let e = ScalarError::from(e);
            self.ctx.fail_extension(e.clone());
            e
        })
    }

    /// Charge application buffers while the returned guard remains alive.
    pub fn charge(&self, bytes: u64) -> std::result::Result<Charge<'_>, ScalarError> {
        self.ctx.charge(bytes).map_err(|e| {
            let e = ScalarError::from(e);
            self.ctx.fail_extension(e.clone());
            e
        })
    }
}

pub trait ScalarFunction: Send + Sync + 'static {
    fn call(&self, context: &ScalarContext<'_>, arguments: &[Term]) -> ScalarResult;

    /// Results must have the same length and order as `arguments`, which holds between
    /// one and [`batch_rows`](Self::batch_rows) rows in input order. A call in a position
    /// that not every row reaches, such as an arm of `IF`, receives one row.
    fn call_batch(
        &self,
        context: &ScalarContext<'_>,
        arguments: &[Vec<Term>],
    ) -> Vec<ScalarResult> {
        arguments.iter().map(|a| self.call(context, a)).collect()
    }

    /// The most rows that one [`call_batch`](Self::call_batch) takes, read once when the
    /// descriptor is made and held between 1 and [`MAX_BATCH_ROWS`]. Batches run one after
    /// another on the query's thread, in input order. A function that answers 1 is called
    /// row by row instead, and those calls may be spread over the worker pool. A closure
    /// answers 1.
    ///
    /// The results of one batch may take at most [`MAX_BATCH_BYTES`] bytes together, and
    /// more ends the query, so a function with large results answers fewer rows.
    fn batch_rows(&self) -> usize {
        MAX_BATCH_ROWS
    }
}

impl<F> ScalarFunction for F
where
    F: Fn(&ScalarContext<'_>, &[Term]) -> ScalarResult + Send + Sync + 'static,
{
    fn call(&self, context: &ScalarContext<'_>, arguments: &[Term]) -> ScalarResult {
        self(context, arguments)
    }

    fn batch_rows(&self) -> usize {
        1
    }
}

#[derive(Clone)]
pub struct ScalarDescriptor {
    pub iri: NamedNode,
    pub arity: std::ops::RangeInclusive<usize>,
    pub volatility: Volatility,
    pub description: Option<String>,
    pub(crate) implementation: Arc<dyn ScalarFunction>,
    /// [`ScalarFunction::batch_rows`], within its bounds.
    pub(crate) batch_rows: usize,
}

impl fmt::Debug for ScalarDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScalarDescriptor")
            .field("iri", &self.iri)
            .field("arity", &self.arity)
            .field("volatility", &self.volatility)
            .finish_non_exhaustive()
    }
}

impl ScalarDescriptor {
    pub fn new(
        iri: impl Into<String>,
        arity: std::ops::RangeInclusive<usize>,
        implementation: impl ScalarFunction,
    ) -> Result<Self> {
        let iri = NamedNode::new(iri.into()).map_err(|e| Error::invalid(e.to_string()))?;
        if arity.is_empty() || *arity.end() > MAX_ARGUMENTS {
            return Err(Error::invalid(
                "invalid application function arity (maximum 128)",
            ));
        }
        Ok(Self {
            iri,
            arity,
            volatility: Volatility::default(),
            description: None,
            batch_rows: implementation.batch_rows().clamp(1, MAX_BATCH_ROWS),
            implementation: Arc::new(implementation),
        })
    }
}

/// Context for one aggregate group. Retained charges last until its accumulator
/// is destroyed. Application state is owned by that accumulator, never this view.
pub struct AggregateContext<'a> {
    pub(crate) scalar: ScalarContext<'a>,
    pub(crate) retained: &'a Charge<'a>,
}

impl AggregateContext<'_> {
    pub fn timestamp(&self) -> oxsdatatypes::DateTime {
        self.scalar.timestamp()
    }

    pub fn check(&self) -> std::result::Result<(), ScalarError> {
        self.scalar.check()
    }

    pub fn charge(&self, bytes: u64) -> std::result::Result<Charge<'_>, ScalarError> {
        self.scalar.charge(bytes)
    }

    /// Account additional retained state before allocating it. The engine releases
    /// these charges when the group accumulator drops, including error paths.
    pub fn retain(&self, bytes: u64) -> std::result::Result<(), ScalarError> {
        self.retained.add(bytes).map_err(|e| {
            let e = ScalarError::from(e);
            self.scalar.ctx.fail_extension(e.clone());
            e
        })
    }
}

pub trait AggregateAccumulator: Send + 'static {
    /// Arguments are owned RDF terms valid for this call. Copying them into the
    /// accumulator requires charging retained state with `context.retain`. An aggregate
    /// with one argument implements this method, and any other implements
    /// [`add_row`](Self::add_row).
    fn add(
        &mut self,
        context: &AggregateContext<'_>,
        argument: &Term,
    ) -> std::result::Result<(), ScalarError> {
        let _ = (context, argument);
        Err(ScalarError::Execution(
            "the accumulator does not take one argument".into(),
        ))
    }

    /// Add one solution of the group, whose arguments have the descriptor's arity. The
    /// slice is empty for an aggregate without arguments.
    fn add_row(
        &mut self,
        context: &AggregateContext<'_>,
        arguments: &[Term],
    ) -> std::result::Result<(), ScalarError> {
        match arguments {
            [argument] => self.add(context, argument),
            _ => Err(ScalarError::Execution(format!(
                "the accumulator does not take {} arguments",
                arguments.len()
            ))),
        }
    }

    /// Add solutions of the group in input order, for an aggregate with one argument.
    /// A batch holds at most [`MAX_BATCH_ROWS`] rows and [`MAX_BATCH_BYTES`] bytes of
    /// terms. No parallel partial aggregation is performed.
    fn add_batch(
        &mut self,
        context: &AggregateContext<'_>,
        arguments: &[Term],
    ) -> std::result::Result<(), ScalarError> {
        for argument in arguments {
            self.add(context, argument)?;
        }
        Ok(())
    }

    /// [`add_batch`](Self::add_batch) for an aggregate with zero or several arguments.
    fn add_rows(
        &mut self,
        context: &AggregateContext<'_>,
        rows: &[Vec<Term>],
    ) -> std::result::Result<(), ScalarError> {
        for arguments in rows {
            self.add_row(context, arguments)?;
        }
        Ok(())
    }

    /// Finish the work that earlier `add` calls deferred, and any cleanup that can fail,
    /// since a destructor cannot report an error. The engine calls it once, in place of
    /// [`finish`](Self::finish), when an argument of a later solution fails. The group's
    /// value is unbound whatever the outcome, and an execution error still ends the query.
    /// An accumulator that does all its work in `add` needs no implementation.
    fn settle(&mut self, context: &AggregateContext<'_>) -> std::result::Result<(), ScalarError> {
        let _ = context;
        Ok(())
    }

    /// Finalize one group. An expression error makes its value unbound; execution
    /// errors are fatal. No finalization occurs after an argument or add domain
    /// error, but destruction always occurs inside the guarded callback boundary.
    fn finish(&mut self, context: &AggregateContext<'_>) -> ScalarResult;
}

pub trait AggregateFactory: Send + Sync + 'static {
    /// Called once per group, including an empty ungrouped aggregate. Explicitly
    /// grouped empty input creates no accumulator. Instances are never shared.
    fn create(
        &self,
        context: &AggregateContext<'_>,
    ) -> std::result::Result<Box<dyn AggregateAccumulator>, ScalarError>;
}

impl<F> AggregateFactory for F
where
    F: Fn(&AggregateContext<'_>) -> std::result::Result<Box<dyn AggregateAccumulator>, ScalarError>
        + Send
        + Sync
        + 'static,
{
    fn create(
        &self,
        context: &AggregateContext<'_>,
    ) -> std::result::Result<Box<dyn AggregateAccumulator>, ScalarError> {
        self(context)
    }
}

#[derive(Clone)]
pub struct AggregateDescriptor {
    pub iri: NamedNode,
    /// The number of arguments that `AGG <iri>(…)` takes, from 0 to [`MAX_ARGUMENTS`]. A
    /// call with another number fails when the query is planned.
    pub arity: usize,
    pub volatility: Volatility,
    pub description: Option<String>,
    pub(crate) implementation: Arc<dyn AggregateFactory>,
}

impl fmt::Debug for AggregateDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AggregateDescriptor")
            .field("iri", &self.iri)
            .field("arity", &self.arity)
            .field("volatility", &self.volatility)
            .finish_non_exhaustive()
    }
}

impl AggregateDescriptor {
    pub fn new(
        iri: impl Into<String>,
        arity: usize,
        implementation: impl AggregateFactory,
    ) -> Result<Self> {
        let iri = NamedNode::new(iri.into()).map_err(|e| Error::invalid(e.to_string()))?;
        if arity > MAX_ARGUMENTS {
            return Err(Error::invalid(
                "invalid application aggregate arity (maximum 128)",
            ));
        }
        Ok(Self {
            iri,
            arity,
            volatility: Volatility::default(),
            description: None,
            implementation: Arc::new(implementation),
        })
    }
}

/// A property-function side is a single RDF term or a query-written RDF list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgumentShape {
    Term,
    List(std::ops::RangeInclusive<usize>),
}

impl ArgumentShape {
    pub(crate) fn accepts(&self, length: usize) -> bool {
        match self {
            Self::Term => length == 1,
            Self::List(range) => range.contains(&length),
        }
    }
    fn maximum(&self) -> usize {
        match self {
            Self::Term => 1,
            Self::List(r) => *r.end(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PropertyPosition {
    Subject(usize),
    Object(usize),
}

/// One invocation's owned bound/unbound arguments. Returned rows have this shape;
/// None preserves the input binding. New bindings require declared output positions.
#[derive(Clone, Debug)]
pub struct PropertyInput {
    pub subject: Vec<Option<Term>>,
    pub object: Vec<Option<Term>>,
}
pub type PropertyRow = PropertyInput;

pub use super::propertyext::{PropertyContext, PropertyReadBatch, PropertyScan, PropertyView};

pub trait PropertyFunction: Send + Sync + 'static {
    fn open<'query>(
        &self,
        context: PropertyContext<'query>,
        input: PropertyInput,
    ) -> std::result::Result<Box<dyn PropertyStream + 'query>, ScalarError>;
}

/// Pulled synchronously once per input solution, without memoizing duplicate inputs.
/// Expression errors discard every provisional row of this invocation; other errors
/// abort the query. Destruction always runs inside the guarded callback boundary.
pub trait PropertyStream: Send {
    fn next(
        &mut self,
        context: &PropertyContext<'_>,
    ) -> std::result::Result<Option<PropertyRow>, ScalarError>;
}

#[derive(Clone)]
pub struct PropertyDescriptor {
    pub iri: NamedNode,
    pub subject: ArgumentShape,
    pub object: ArgumentShape,
    pub required: Vec<PropertyPosition>,
    pub produces: Vec<PropertyPosition>,
    pub volatility: Volatility,
    pub description: Option<String>,
    pub cardinality_factor: Option<f64>,
    /// Whether the rows the function returns for a prefix of its input solutions are a
    /// prefix of the rows it returns for all of them, with nothing else depending on how
    /// much of the input it saw. A cursor then calls it on its input a batch at a time,
    /// so that a LIMIT above stops the input early. It is false by default, and the
    /// cursor then collects the whole input before the first call.
    pub prefix_output: bool,
    pub(crate) implementation: Arc<dyn PropertyFunction>,
}

impl fmt::Debug for PropertyDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PropertyDescriptor")
            .field("iri", &self.iri)
            .field("subject", &self.subject)
            .field("object", &self.object)
            .field("required", &self.required)
            .field("produces", &self.produces)
            .field("volatility", &self.volatility)
            .finish_non_exhaustive()
    }
}

impl PropertyDescriptor {
    pub fn new(
        iri: impl Into<String>,
        subject: ArgumentShape,
        object: ArgumentShape,
        required: Vec<PropertyPosition>,
        produces: Vec<PropertyPosition>,
        implementation: impl PropertyFunction,
    ) -> Result<Self> {
        let descriptor = Self {
            iri: NamedNode::new(iri.into()).map_err(|e| Error::invalid(e.to_string()))?,
            subject,
            object,
            required,
            produces,
            implementation: Arc::new(implementation),
            volatility: Volatility::default(),
            description: None,
            cardinality_factor: None,
            prefix_output: false,
        };
        descriptor.validate()?;
        Ok(descriptor)
    }
    fn validate(&self) -> Result<()> {
        NamedNode::new(self.iri.as_str())
            .map_err(|_| Error::invalid("invalid property function IRI"))?;
        for shape in [&self.subject, &self.object] {
            if matches!(shape, ArgumentShape::List(r) if r.is_empty()) {
                return Err(Error::invalid("invalid property argument shape"));
            }
        }
        if self.subject.maximum().saturating_add(self.object.maximum()) > MAX_ARGUMENTS {
            return Err(Error::invalid("property arguments exceed maximum 128"));
        }
        let mut seen = rustc_hash::FxHashSet::default();
        for position in self.required.iter().chain(&self.produces) {
            let (shape, index) = match position {
                PropertyPosition::Subject(i) => (&self.subject, *i),
                PropertyPosition::Object(i) => (&self.object, *i),
            };
            if index >= shape.maximum() || !seen.insert(*position) {
                return Err(Error::invalid("invalid or duplicate property position"));
            }
        }
        if self
            .cardinality_factor
            .is_some_and(|f| !f.is_finite() || f < 0.0)
        {
            return Err(Error::invalid("invalid property cardinality factor"));
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct ExtensionRegistryBuilder {
    scalars: FxHashMap<String, Arc<ScalarDescriptor>>,
    aggregates: FxHashMap<String, Arc<AggregateDescriptor>>,
    properties: FxHashMap<String, Arc<PropertyDescriptor>>,
}

impl ExtensionRegistryBuilder {
    pub fn register_scalar(&mut self, descriptor: ScalarDescriptor) -> Result<&mut Self> {
        let iri = descriptor.iri.as_str();
        NamedNode::new(iri).map_err(|_| Error::invalid("invalid application function IRI"))?;
        if descriptor.arity.is_empty() || *descriptor.arity.end() > MAX_ARGUMENTS {
            return Err(Error::invalid(
                "invalid application function arity (maximum 128)",
            ));
        }
        if super::expr::is_cast(iri)
            || super::catalog::extension_functions()
                .iter()
                .any(|s| s == iri)
            || super::catalog::extension_aggregates()
                .iter()
                .any(|s| s == iri)
        {
            return Err(Error::invalid(
                "application function cannot replace a built-in function or aggregate",
            ));
        }
        if self.scalars.contains_key(iri) || self.aggregates.contains_key(iri) {
            return Err(Error::invalid("duplicate application function IRI"));
        }
        self.scalars.insert(iri.to_owned(), Arc::new(descriptor));
        Ok(self)
    }

    pub fn register_aggregate(&mut self, descriptor: AggregateDescriptor) -> Result<&mut Self> {
        let iri = descriptor.iri.as_str();
        NamedNode::new(iri).map_err(|_| Error::invalid("invalid application aggregate IRI"))?;
        if descriptor.arity > MAX_ARGUMENTS {
            return Err(Error::invalid(
                "invalid application aggregate arity (maximum 128)",
            ));
        }
        if super::expr::is_cast(iri)
            || super::catalog::extension_functions()
                .iter()
                .any(|s| s == iri)
            || super::catalog::extension_aggregates()
                .iter()
                .any(|s| s == iri)
        {
            return Err(Error::invalid(
                "application aggregate cannot replace a built-in function or aggregate",
            ));
        }
        if self.scalars.contains_key(iri) || self.aggregates.contains_key(iri) {
            return Err(Error::invalid("duplicate application expression IRI"));
        }
        self.aggregates.insert(iri.to_owned(), Arc::new(descriptor));
        Ok(self)
    }

    pub fn register_property(&mut self, descriptor: PropertyDescriptor) -> Result<&mut Self> {
        descriptor.validate()?;
        let iri = descriptor.iri.as_str();
        if super::catalog::property_functions()
            .iter()
            .any(|s| s == iri)
            || crate::geo::vocab::SpatialPfKind::from_iri(iri).is_some()
        {
            return Err(Error::invalid(
                "application property cannot replace a built-in property function",
            ));
        }
        if self.properties.contains_key(iri) {
            return Err(Error::invalid("duplicate application property IRI"));
        }
        self.properties.insert(iri.to_owned(), Arc::new(descriptor));
        Ok(self)
    }

    pub fn build(self) -> Arc<ExtensionRegistry> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Arc::new(ExtensionRegistry {
            identity: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            scalars: self.scalars,
            aggregates: self.aggregates,
            properties: self.properties,
        })
    }
}

/// Immutable; building another registry gives it a distinct process-local identity.
#[derive(Debug)]
pub struct ExtensionRegistry {
    identity: u64,
    scalars: FxHashMap<String, Arc<ScalarDescriptor>>,
    aggregates: FxHashMap<String, Arc<AggregateDescriptor>>,
    properties: FxHashMap<String, Arc<PropertyDescriptor>>,
}

impl ExtensionRegistry {
    pub fn builder() -> ExtensionRegistryBuilder {
        ExtensionRegistryBuilder::default()
    }

    pub fn identity(&self) -> u64 {
        self.identity
    }

    pub fn scalar(&self, iri: &str) -> Option<&Arc<ScalarDescriptor>> {
        self.scalars.get(iri)
    }

    pub fn aggregate(&self, iri: &str) -> Option<&Arc<AggregateDescriptor>> {
        self.aggregates.get(iri)
    }

    pub fn property(&self, iri: &str) -> Option<&Arc<PropertyDescriptor>> {
        self.properties.get(iri)
    }

    pub fn is_empty(&self) -> bool {
        self.scalars.is_empty() && self.aggregates.is_empty() && self.properties.is_empty()
    }

    pub(crate) fn references(&self, p: &GraphPattern) -> bool {
        use super::walk::{Algebra, visit_algebra_inline};
        visit_algebra_inline(Algebra::Pattern(p), |item| match item {
            Algebra::Pattern(GraphPattern::Bgp { patterns })
                if patterns.iter().any(|t| matches!(&t.predicate,
                    spargebra::term::NamedNodePattern::NamedNode(p) if self.properties.contains_key(p.as_str()))) =>
            {
                Err(())
            }
            Algebra::Aggregate(AggregateExpression::FunctionCall {
                name: AggregateFunction::Custom(n),
                ..
            }) if self.aggregates.contains_key(n.as_str()) => Err(()),
            Algebra::Aggregate(AggregateExpression::Call { name, .. })
                if self.aggregates.contains_key(name.as_str()) =>
            {
                Err(())
            }
            Algebra::Expr(Expression::FunctionCall(Function::Custom(n), args))
                if self.scalars.contains_key(n.as_str())
                    || (super::expr::is_dynamic_call(n.as_str())
                        && match args.first() {
                            Some(Expression::NamedNode(target)) => self.scalars.contains_key(target.as_str()),
                            Some(_) => !self.scalars.is_empty(),
                            None => false,
                        }) =>
            {
                Err(())
            }
            _ => Ok(()),
        })
        .is_err()
    }
}
