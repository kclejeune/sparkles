//! The options, limits and working state of an operation.

use super::context::{ScopedEntry, ScopedKey};
use super::error::{ErrorCode, JsonLdError, Result};
use super::loader::{ContextLoader, OfflineLoader, RemoteDocument};
use super::value::{Map, map_size, names_size, shallow_size};
use rustc_hash::FxHashMap;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// How many steps run between two cancellation checks.
pub(super) const CANCEL_EVERY: u64 = 256;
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
    /// Nested values, contexts and embedded nodes. The processor moves to another stack
    /// segment as it descends, but copying, writing and dropping a [`Value`] recurse on
    /// the caller's stack, so a much higher limit needs a larger stack.
    pub max_depth: usize,
    /// Different remote contexts loaded in total, and how deep contexts load one another.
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

/// Takes a number of bytes that the operation is about to use from the caller's budget, and
/// answers whether they were left. The operation asks again for less after a refusal, and
/// fails when that is refused too. It gives nothing back.
pub type MemoryCheck = Arc<dyn Fn(u64) -> bool + Send + Sync>;

/// The bytes asked of a [`MemoryCheck`] at once, when that many are left.
const MEMORY_BATCH: u64 = 64 << 10;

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
    /// A budget that the operation shares with other work, besides [`Limits::max_bytes`].
    pub memory: Option<MemoryCheck>,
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
            memory: None,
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
    /// What the caller's budget has granted of `bytes`.
    granted: Cell<u64>,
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
            granted: Cell::new(0),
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

    /// Count a map that is about to be built, whose names take `names` bytes.
    pub(super) fn charge_map(&self, entries: usize, names: usize) -> Result<()> {
        self.charge_bytes((size_of::<Value>() + map_size(entries) + names) as u64)
    }

    /// Count an array that is about to be built, without what its items hold.
    pub(super) fn charge_array(&self, items: usize) -> Result<()> {
        self.charge_bytes((items as u64 + 1) * size_of::<Value>() as u64)
    }

    /// Count the entries of a map that are about to be copied into one.
    pub(super) fn charge_entries(&self, map: &Map) -> Result<()> {
        self.charge_map(map.len(), names_size(map))?;
        map.values().try_for_each(|v| self.charge_deep(v))
    }

    /// The entries of a map in code point order, whether or not the build of serde_json
    /// keeps the insertion order. The list is counted before it is made.
    pub(super) fn entries<'m>(&self, map: &'m Map) -> Result<Vec<(&'m String, &'m Value)>> {
        self.charge_bytes((map.len() * size_of::<(&String, &Value)>()) as u64)?;
        let mut all: Vec<_> = map.iter().collect();
        if !all.is_sorted_by(|a, b| a.0 <= b.0) {
            all.sort_unstable_by(|a, b| a.0.cmp(b.0));
        }
        Ok(all)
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
        let granted = self.granted.get();
        if let Some(take) = &self.opts.memory
            && now > granted
        {
            let need = now - granted;
            let batch = need.max(MEMORY_BATCH);
            let taken = if take(batch) {
                batch
            } else if batch > need && take(need) {
                need
            } else {
                return Err(JsonLdError::Limit {
                    what: "working memory",
                    limit: granted,
                });
            };
            self.granted.set(granted.saturating_add(taken));
        }
        Ok(())
    }

    /// Count a whole value that is about to be cloned.
    pub(super) fn charge_deep(&self, value: &Value) -> Result<()> {
        self.charge(value)?;
        match value {
            Value::Array(a) => self.nested(|| a.iter().try_for_each(|v| self.charge_deep(v))),
            Value::Object(m) => self.nested(|| m.values().try_for_each(|v| self.charge_deep(v))),
            _ => Ok(()),
        }
    }

    /// Fail when a value nests deeper than the limit. Every value from outside passes here
    /// first, since comparing, copying or printing one recurses without a check.
    pub(super) fn check_depth(&self, value: &Value) -> Result<()> {
        match value {
            Value::Array(a) => self.nested(|| a.iter().try_for_each(|v| self.check_depth(v))),
            Value::Object(m) => self.nested(|| m.values().try_for_each(|v| self.check_depth(v))),
            _ => Ok(()),
        }
    }

    /// How many arrays and maps a value nests, with itself. It fails as
    /// [`Processor::check_depth`] does, and counts a step for each value.
    pub(super) fn containers(&self, value: &Value) -> Result<usize> {
        match value {
            Value::Array(a) => self.nested(|| self.around(a.iter())),
            Value::Object(m) => self.nested(|| self.around(m.values())),
            _ => Ok(0),
        }
    }

    /// One more than what the deepest of `values` nests. Each value is a step of its own, so
    /// that a long array of scalars also polls for cancellation as it goes.
    fn around<'v>(&self, values: impl Iterator<Item = &'v Value>) -> Result<usize> {
        let mut deepest = 0;
        for value in values {
            self.step(1)?;
            deepest = deepest.max(self.containers(value)?);
        }
        Ok(deepest + 1)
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
        let result = on_stack(f);
        self.depth.set(depth);
        result
    }

    /// The document at `iri`, from the loader the first time. A new document counts
    /// against the limit of remote contexts, whether a context names or imports it.
    pub(super) fn load(&self, iri: &str) -> Result<Rc<RemoteDocument>> {
        if let Some(d) = self.documents.borrow().get(iri) {
            return Ok(d.clone());
        }
        self.step(1)?;
        if self.documents.borrow().len() >= self.opts.limits.max_remote_contexts {
            return Err(JsonLdError::new(
                ErrorCode::ContextOverflow,
                format!(
                    "more than {} remote contexts are loaded",
                    self.opts.limits.max_remote_contexts
                ),
            ));
        }
        let document = self
            .opts
            .loader
            .load(iri)
            .map_err(|source| JsonLdError::Load {
                iri: iri.to_string(),
                source,
            })?;
        self.check_depth(&document.document)?;
        self.charge_bytes((iri.len() + size_of::<RemoteDocument>()) as u64)?;
        let document = Rc::new(document);
        self.documents
            .borrow_mut()
            .insert(iri.to_string(), document.clone());
        Ok(document)
    }
}

/// Run `f` on a new stack segment when little of this one is left.
pub(super) fn on_stack<T>(f: impl FnOnce() -> T) -> T {
    stacker::maybe_grow(STACK_RED_ZONE, STACK_SEGMENT, f)
}
