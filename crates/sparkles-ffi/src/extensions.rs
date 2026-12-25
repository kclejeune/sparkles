//! Query functions written in Java (spec P03 §7), called through UniFFI's callback
//! interfaces with one crossing per batch of rows.
//!
//! The rows go to Java as
//!
//! ```text
//! u8   version
//! u32  rows
//! u16  columns
//! term[rows × columns]
//! ```
//!
//! in the encoding of [`encode`], without repeats. The values come back as one item per
//! row, where tag 0 is an expression error. Blank nodes carry the labels Jena knows them
//! by, in both directions.

use crate::encode::{self, ENCODING_VERSION, Item, Reader};
use crate::error::{ErrorKind, FfiError, FfiResult};
use crate::labels::Labels;
use oxrdf::Term;
use parking_lot::RwLock;
use sparkles::sparql::extensions::{
    AggregateContext, AggregateDescriptor, ExtensionRegistry, ScalarContext, ScalarDescriptor,
    ScalarError, Volatility,
};
use sparkles_binding_support::callbacks::{
    self, Accumulated, CallbackFailure, ForeignAggregate, ForeignScalar,
};
use std::ops::RangeInclusive;
use std::sync::Arc;

/// A Java exception other than an expression error, which ends the query.
#[derive(Debug, uniffi::Error)]
pub enum FfiCallbackError {
    Failed {
        /// the exception's class, which is all that the query's error says of it
        detail: String,
    },
}

impl std::fmt::Display for FfiCallbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self::Failed { detail } = self;
        f.write_str(detail)
    }
}

impl std::error::Error for FfiCallbackError {}

impl From<uniffi::UnexpectedUniFFICallbackError> for FfiCallbackError {
    fn from(_: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed {
            detail: "the callback bridge failed".into(),
        }
    }
}

impl From<FfiCallbackError> for ScalarError {
    fn from(error: FfiCallbackError) -> Self {
        let FfiCallbackError::Failed { detail } = error;
        CallbackFailure::new(&detail).into()
    }
}

/// A scalar function in Java.
#[uniffi::export(callback_interface)]
pub trait FfiScalarFunction: Send + Sync {
    /// The values of a batch of argument rows. It may be called from several threads.
    fn call_batch(&self, rows: Vec<u8>) -> Result<Vec<u8>, FfiCallbackError>;
}

/// An aggregate in Java, whose accumulators are named by `group`.
#[uniffi::export(callback_interface)]
pub trait FfiAggregateFunction: Send + Sync {
    /// Add a batch of argument rows to a group, which the first call creates, and with
    /// `finish` take its value. An empty `rows` adds nothing. An empty answer means that
    /// the group goes on, tag 0 is an expression error and a term is the value. Java
    /// forgets the group with the last two.
    fn accumulate(
        &self,
        group: u64,
        rows: Vec<u8>,
        finish: bool,
    ) -> Result<Vec<u8>, FfiCallbackError>;

    /// Forget a group that ends without a value. A failure ends the query unless it is
    /// failing already.
    fn discard(&self, group: u64) -> Result<(), FfiCallbackError>;
}

/// The volatility of a function (P03 §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FfiVolatility {
    Immutable,
    Stable,
    Volatile,
}

impl From<FfiVolatility> for Volatility {
    fn from(v: FfiVolatility) -> Self {
        match v {
            FfiVolatility::Immutable => Self::Immutable,
            FfiVolatility::Stable => Self::Stable,
            FfiVolatility::Volatile => Self::Volatile,
        }
    }
}

#[derive(Clone)]
enum Entry {
    Scalar {
        iri: String,
        arity: RangeInclusive<usize>,
        volatility: Volatility,
        function: Arc<dyn FfiScalarFunction>,
    },
    Aggregate {
        iri: String,
        arity: usize,
        volatility: Volatility,
        function: Arc<dyn FfiAggregateFunction>,
    },
}

/// The functions a query may call in Java. A query takes the functions registered when it
/// is prepared and holds them until its results close.
#[derive(Default, uniffi::Object)]
pub struct FfiExtensions {
    entries: RwLock<Vec<Entry>>,
}

#[uniffi::export]
impl FfiExtensions {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Register a scalar function that takes between `min_args` and `max_args` arguments.
    pub fn add_scalar(
        &self,
        iri: String,
        min_args: u32,
        max_args: u32,
        volatility: FfiVolatility,
        function: Box<dyn FfiScalarFunction>,
    ) -> FfiResult<()> {
        self.add(Entry::Scalar {
            iri,
            arity: min_args as usize..=max_args as usize,
            volatility: volatility.into(),
            function: function.into(),
        })
    }

    /// Register an aggregate that `AGG <iri>(…)` calls with `args` arguments.
    pub fn add_aggregate(
        &self,
        iri: String,
        args: u32,
        volatility: FfiVolatility,
        function: Box<dyn FfiAggregateFunction>,
    ) -> FfiResult<()> {
        self.add(Entry::Aggregate {
            iri,
            arity: args as usize,
            volatility: volatility.into(),
            function: function.into(),
        })
    }
}

impl FfiExtensions {
    /// Keep `entry` if the engine's registry accepts it beside the others.
    fn add(&self, entry: Entry) -> FfiResult<()> {
        let mut entries = self.entries.write();
        let mut all = entries.clone();
        all.push(entry);
        registry(&all, &Labels::default())?;
        *entries = all;
        Ok(())
    }

    /// The engine's registry for a query whose blank nodes have `labels`.
    pub(crate) fn registry(&self, labels: &Labels) -> FfiResult<Arc<ExtensionRegistry>> {
        Ok(registry(&self.entries.read(), labels)?)
    }
}

fn registry(entries: &[Entry], labels: &Labels) -> sparkles::Result<Arc<ExtensionRegistry>> {
    let mut registry = ExtensionRegistry::builder();
    for entry in entries {
        match entry {
            Entry::Scalar {
                iri,
                arity,
                volatility,
                function,
            } => registry.register_scalar(scalar(
                iri,
                arity.clone(),
                *volatility,
                function.clone(),
                labels.clone(),
            )?)?,
            Entry::Aggregate {
                iri,
                arity,
                volatility,
                function,
            } => registry.register_aggregate(aggregate(
                iri,
                *arity,
                *volatility,
                function.clone(),
                labels.clone(),
            )?)?,
        };
    }
    Ok(registry.build())
}

fn scalar(
    iri: &str,
    arity: RangeInclusive<usize>,
    volatility: Volatility,
    function: Arc<dyn FfiScalarFunction>,
    labels: Labels,
) -> sparkles::Result<ScalarDescriptor> {
    callbacks::scalar(iri, arity, volatility, JavaScalar { function, labels })
}

fn aggregate(
    iri: &str,
    arity: usize,
    volatility: Volatility,
    function: Arc<dyn FfiAggregateFunction>,
    labels: Labels,
) -> sparkles::Result<AggregateDescriptor> {
    callbacks::aggregate(iri, arity, volatility, JavaAggregate { function, labels })
}

/// The rows of a batch as they cross. The label tables are read here and in the decoders
/// only, never while Java runs, which may write them.
fn encode_rows(labels: &Labels, rows: &mut dyn ExactSizeIterator<Item = &[Term]>) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64 + rows.len() * 32);
    let count = rows.len() as u32;
    buf.push(ENCODING_VERSION as u8);
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&[0; 2]);
    let mut columns = 0;
    labels.with(|_, label| {
        for row in rows {
            columns = row.len() as u16;
            for term in row {
                encode::write_term(&mut buf, term, label);
            }
        }
    });
    buf[5..7].copy_from_slice(&columns.to_le_bytes());
    buf
}

/// The next value of an answer, `None` for an expression error.
fn value(reader: &mut Reader<'_>) -> FfiResult<Option<Term>> {
    match reader.item()? {
        Item::Term(term) => Ok(Some(term)),
        Item::None => Ok(None),
        Item::DefaultGraph | Item::UnionGraph => Err(FfiError::new(
            ErrorKind::Malformed,
            "a callback returned a graph marker",
        )),
    }
}

fn malformed(error: FfiError) -> ScalarError {
    let FfiError::Engine { detail, .. } = error;
    CallbackFailure::new(&detail).into()
}

struct JavaScalar {
    function: Arc<dyn FfiScalarFunction>,
    labels: Labels,
}

impl ForeignScalar for JavaScalar {
    fn call(
        &self,
        context: &ScalarContext<'_>,
        rows: &[Vec<Term>],
    ) -> Result<Vec<Option<Term>>, ScalarError> {
        let batch = encode_rows(&self.labels, &mut rows.iter().map(Vec::as_slice));
        let _batch = context.charge(batch.len() as u64)?;
        let answer = self.function.call_batch(batch)?;
        let _answer = context.charge(answer.len() as u64)?;
        self.labels
            .with(|resolve, _| {
                let mut reader = Reader::new(&answer, resolve);
                let mut values = Vec::with_capacity(rows.len());
                // One value too many is enough for the engine to refuse the answer.
                while !reader.at_end() && values.len() <= rows.len() {
                    values.push(value(&mut reader)?);
                }
                Ok(values)
            })
            .map_err(malformed)
    }
}

struct JavaAggregate {
    function: Arc<dyn FfiAggregateFunction>,
    labels: Labels,
}

impl ForeignAggregate for JavaAggregate {
    type Batch = Vec<u8>;

    fn encode(&self, rows: &mut dyn ExactSizeIterator<Item = &[Term]>) -> (Self::Batch, u64) {
        let batch = encode_rows(&self.labels, rows);
        let bytes = batch.len() as u64;
        (batch, bytes)
    }

    fn accumulate(
        &self,
        context: &AggregateContext<'_>,
        group: u64,
        rows: Option<Self::Batch>,
        finish: bool,
    ) -> Result<Accumulated, ScalarError> {
        let answer = self
            .function
            .accumulate(group, rows.unwrap_or_default(), finish)?;
        if answer.is_empty() {
            return Ok(Accumulated::More);
        }
        let _answer = context.charge(answer.len() as u64)?;
        self.labels
            .with(|resolve, _| {
                let mut reader = Reader::new(&answer, resolve);
                let value = value(&mut reader)?;
                if !reader.at_end() {
                    return Err(FfiError::new(
                        ErrorKind::Malformed,
                        "an aggregate callback returned more than one value",
                    ));
                }
                Ok(value.map_or(Accumulated::Expression, Accumulated::Value))
            })
            .map_err(malformed)
    }

    fn discard(&self, group: u64) -> Result<(), ScalarError> {
        Ok(self.function.discard(group)?)
    }
}
