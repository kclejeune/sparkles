//! The options, limits and working state of an operation.

use super::context::{ScopedEntry, ScopedKey};
use super::error::{JsonLdError, Result};
use super::loader::{ContextLoader, OfflineLoader, RemoteDocument};
use super::value::shallow_size;
use rustc_hash::FxHashMap;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// How many steps run between two cancellation checks.
const CANCEL_EVERY: u64 = 256;
/// Stack kept free before a nested step, and the segment added when less is left.
const STACK_RED_ZONE: usize = 256 << 10;
const STACK_SEGMENT: usize = 2 << 20;

/// How `@direction` is written to and read from RDF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdfDirection {
    /// A datatype IRI of the `https://www.w3.org/ns/i18n#` namespace.
    I18nDatatype,
    /// A blank node with `rdf:value`, `rdf:language` and `rdf:direction`.
    CompoundLiteral,
}

/// When framing embeds a node in the place that refers to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Embed {
    /// At every reference, except where that would make a cycle.
    Always,
    /// At the first reference below each top-level match.
    #[default]
    Once,
    /// Nowhere.
    Never,
}

/// What an operation may use before it fails with [`JsonLdError::Limit`].
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Nested values, contexts and embedded nodes.
    pub max_depth: usize,
    /// Contexts loaded one inside another.
    pub max_remote_contexts: usize,
    /// Values, term definitions and frame comparisons handled in total.
    pub max_steps: u64,
    /// Estimated bytes of all the values that the operation builds, which counts the
    /// intermediate forms as well as the result.
    pub max_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_depth: 512,
            max_remote_contexts: 32,
            max_steps: 1 << 30,
            max_bytes: 4 << 30,
        }
    }
}

/// Answers whether the operation should stop.
pub type CancelCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// The options of the JSON-LD API and of framing. The default is JSON-LD 1.1 processing
/// that loads no remote context.
#[derive(Clone)]
pub struct Options {
    /// The base IRI of the input. Without one, relative IRIs stay relative, and conversion
    /// to RDF drops them.
    pub base: Option<String>,
    /// The context that expansion starts from.
    pub expand_context: Option<Value>,
    /// Replace an array of one value by the value when compacting.
    pub compact_arrays: bool,
    /// Write IRIs relative to the base when compacting.
    pub compact_to_relative: bool,
    pub rdf_direction: Option<RdfDirection>,
    /// Read `xsd:integer`, `xsd:double` and `xsd:boolean` literals into JSON numbers and
    /// booleans, which can change their lexical form.
    pub use_native_types: bool,
    /// Keep `rdf:type` as a property rather than `@type`.
    pub use_rdf_type: bool,
    pub embed: Embed,
    /// Leave out of framed nodes the properties that the frame does not name.
    pub explicit: bool,
    /// Leave out the properties that the frame names and the node lacks.
    pub omit_default: bool,
    /// Match only the nodes that match every property of the frame.
    pub require_all: bool,
    /// Write a single framed node at the top level rather than in `@graph`.
    pub omit_graph: bool,
    /// Drop the `@id` of framed blank nodes that nothing else in the result names.
    pub prune_blank_node_identifiers: bool,
    pub loader: Arc<dyn ContextLoader>,
    pub limits: Limits,
    pub cancel: Option<CancelCheck>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            base: None,
            expand_context: None,
            compact_arrays: true,
            compact_to_relative: true,
            rdf_direction: None,
            use_native_types: false,
            use_rdf_type: false,
            embed: Embed::Once,
            explicit: false,
            omit_default: false,
            require_all: false,
            omit_graph: true,
            prune_blank_node_identifiers: true,
            loader: Arc::new(OfflineLoader),
            limits: Limits::default(),
            cancel: None,
        }
    }
}

impl Options {
    /// Stop once `flag` is set.
    pub fn with_cancel_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.cancel = Some(Arc::new(move || flag.load(Ordering::Relaxed)));
        self
    }
}

/// One operation: its options, what it has used of its limits, and the remote contexts it
/// has loaded.
pub(super) struct Processor<'a> {
    pub(super) opts: &'a Options,
    steps: Cell<u64>,
    bytes: Cell<u64>,
    depth: Cell<usize>,
    documents: RefCell<FxHashMap<String, Rc<RemoteDocument>>>,
    pub(super) scoped: RefCell<FxHashMap<ScopedKey, ScopedEntry>>,
}

impl<'a> Processor<'a> {
    pub(super) fn new(opts: &'a Options) -> Self {
        Processor {
            opts,
            steps: Cell::new(0),
            bytes: Cell::new(0),
            depth: Cell::new(0),
            documents: RefCell::default(),
            scoped: RefCell::default(),
        }
    }

    /// Count `n` steps, and look whether the caller wants to stop.
    pub(super) fn step(&self, n: u64) -> Result<()> {
        let before = self.steps.get();
        let now = before.saturating_add(n);
        self.steps.set(now);
        if now > self.opts.limits.max_steps {
            return Err(JsonLdError::Limit {
                what: "processing work",
                limit: self.opts.limits.max_steps,
            });
        }
        if (before == 0 || now / CANCEL_EVERY != before / CANCEL_EVERY)
            && self.opts.cancel.as_ref().is_some_and(|c| c())
        {
            return Err(JsonLdError::Cancelled);
        }
        Ok(())
    }

    /// Count the memory of a value that is about to be built, without what it contains.
    pub(super) fn charge(&self, value: &Value) -> Result<()> {
        self.charge_bytes(shallow_size(value))
    }

    pub(super) fn charge_bytes(&self, n: u64) -> Result<()> {
        self.step(1)?;
        let now = self.bytes.get().saturating_add(n);
        self.bytes.set(now);
        if now > self.opts.limits.max_bytes {
            return Err(JsonLdError::Limit {
                what: "working memory",
                limit: self.opts.limits.max_bytes,
            });
        }
        Ok(())
    }

    /// Count a whole value that is about to be cloned.
    pub(super) fn charge_deep(&self, value: &Value) -> Result<()> {
        self.charge(value)?;
        match value {
            Value::Array(a) => a.iter().try_for_each(|v| self.charge_deep(v)),
            Value::Object(m) => m.values().try_for_each(|v| self.charge_deep(v)),
            _ => Ok(()),
        }
    }

    /// Run a step one level deeper, on a new stack segment when little stack is left.
    pub(super) fn nested<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let depth = self.depth.get();
        if depth >= self.opts.limits.max_depth {
            return Err(JsonLdError::Limit {
                what: "nesting depth",
                limit: self.opts.limits.max_depth as u64,
            });
        }
        self.step(1)?;
        self.depth.set(depth + 1);
        let result = stacker::maybe_grow(STACK_RED_ZONE, STACK_SEGMENT, f);
        self.depth.set(depth);
        result
    }

    /// The document at `iri`, from the loader the first time.
    pub(super) fn load(&self, iri: &str) -> Result<Rc<RemoteDocument>> {
        if let Some(d) = self.documents.borrow().get(iri) {
            return Ok(d.clone());
        }
        self.step(1)?;
        let document = self
            .opts
            .loader
            .load(iri)
            .map_err(|source| JsonLdError::Load {
                iri: iri.to_string(),
                source,
            })?;
        let document = Rc::new(document);
        self.documents
            .borrow_mut()
            .insert(iri.to_string(), document.clone());
        Ok(document)
    }
}
