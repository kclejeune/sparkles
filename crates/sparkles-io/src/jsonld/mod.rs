//! The JSON-LD 1.1 processing algorithms and JSON-LD 1.1 framing.
//!
//! The parsers and serializers of [`crate::io`] stream RDF from and to the plain forms of
//! JSON-LD. This module implements the document algorithms of the W3C API: expansion,
//! compaction against a context, flattening, framing, and the conversions between
//! expanded documents and RDF. They work on whole documents in memory, since a node's
//! place in the result depends on the rest of the graph. [`Limits`] bounds what one
//! operation uses, and [`Options::cancel`] stops it.
//!
//! No operation fetches anything. A document that names a remote context fails unless
//! [`Options::loader`] serves that context, and the default loader serves none. See
//! [`MapLoader`] for local contexts and [`PolicyLoader`] for a transport restricted to
//! permitted origins.
//!
//! JSON-LD 1.1 has no form for RDF 1.2 triple terms, so [`from_rdf`] refuses them. The
//! JSON-LD 1.0 processing mode is not implemented.
//!
//! ```
//! use serde_json::json;
//! use sparkles_io::jsonld::{self, Options};
//!
//! let expanded = json!([{
//!     "@id": "http://example.org/alice",
//!     "http://xmlns.com/foaf/0.1/name": [{"@value": "Alice"}]
//! }]);
//! let context = json!({"name": "http://xmlns.com/foaf/0.1/name"});
//! let compacted = jsonld::compact(&expanded, &context, &Options::default())?;
//! assert_eq!(
//!     compacted,
//!     json!({
//!         "@context": {"name": "http://xmlns.com/foaf/0.1/name"},
//!         "@id": "http://example.org/alice",
//!         "name": "Alice"
//!     })
//! );
//! # Ok::<(), jsonld::JsonLdError>(())
//! ```

mod canonical;
mod compact;
mod context;
mod error;
mod expand;
mod flatten;
mod frame;
mod inverse;
mod iri;
mod loader;
mod options;
mod rdf;
#[cfg(test)]
mod tests;
mod value;

pub use error::{ErrorCode, JsonLdError};
pub use loader::{
    ContextLoader, LoadError, MapLoader, OfflineLoader, PolicyLoader, RemoteDocument, RemotePolicy,
};
pub use options::{CancelCheck, Embed, Limits, MemoryCheck, Options, RdfDirection};
pub use rdf::GeneralizedQuad;
pub use value::estimated_size;

use context::Scope;
use error::Result;
use flatten::NodeMap;
use options::Processor;
use oxrdf::{NamedOrBlankNode, Quad};
use serde_json::Value;
use std::borrow::Borrow;

/// The document form that an operation writes.
#[derive(Clone, Debug, PartialEq)]
pub enum Form {
    Expanded,
    /// Compacted with a context, or with a map that has an `@context` entry.
    Compacted(Value),
    /// Flattened, and with a context also compacted.
    Flattened(Option<Value>),
    /// Framed, and compacted with the frame's `@context`.
    Framed(Value),
}

/// Expand a document to an array of node objects.
pub fn expand(input: &Value, options: &Options) -> Result<Value> {
    transform(input, &Form::Expanded, options)
}

/// Expand a document, and compact it with `context`.
pub fn compact(input: &Value, context: &Value, options: &Options) -> Result<Value> {
    let p = Processor::new(options);
    let expanded = p.expand_input(input)?;
    p.compact_document(&expanded, context, false)
}

/// Gather the properties of each node in one node object, and compact the result when a
/// context is given.
pub fn flatten(input: &Value, context: Option<&Value>, options: &Options) -> Result<Value> {
    let p = Processor::new(options);
    let expanded = p.expand_input(input)?;
    p.flatten_document(expanded, context)
}

/// Arrange the nodes of a document in the tree that `frame` describes.
pub fn frame(input: &Value, frame: &Value, options: &Options) -> Result<Value> {
    let p = Processor::new(options);
    let expanded = p.expand_input(input)?;
    p.frame_document(expanded, frame)
}

/// Write a document in another form.
pub fn transform(input: &Value, form: &Form, options: &Options) -> Result<Value> {
    let p = Processor::new(options);
    let expanded = p.expand_input(input)?;
    p.write_form(expanded, form)
}

/// The RDF quads of a document. Relative and malformed IRIs, malformed language tags and
/// blank node predicates are left out, as the specification requires. Blank nodes get new
/// labels, and a triple that the document states in two ways can appear twice.
pub fn to_rdf(input: &Value, options: &Options) -> Result<Vec<Quad>> {
    let p = Processor::new(options);
    let mut quads = Vec::new();
    let map = NodeMap::new(&p, p.expand_input(input)?)?;
    p.write_rdf(map, false, &mut |q| {
        if let NamedOrBlankNode::NamedNode(predicate) = q.predicate {
            quads.push(Quad::new(q.subject, predicate, q.object, q.graph_name));
        }
    })?;
    Ok(quads)
}

/// The quads of a document as generalized RDF, which keeps blank node predicates.
pub fn to_generalized_rdf(input: &Value, options: &Options) -> Result<Vec<GeneralizedQuad>> {
    let p = Processor::new(options);
    let mut quads = Vec::new();
    let map = NodeMap::new(&p, p.expand_input(input)?)?;
    p.write_rdf(map, true, &mut |q| quads.push(q))?;
    Ok(quads)
}

/// The expanded document of a set of quads, with RDF collections as list objects.
pub fn from_rdf<Q: Borrow<Quad>>(
    quads: impl IntoIterator<Item = Q>,
    options: &Options,
) -> Result<Value> {
    transform_rdf(quads, &Form::Expanded, options)
}

/// A set of quads as a document of the given form.
pub fn transform_rdf<Q: Borrow<Quad>>(
    quads: impl IntoIterator<Item = Q>,
    form: &Form,
    options: &Options,
) -> Result<Value> {
    try_transform_rdf(quads.into_iter().map(Ok::<Q, JsonLdError>), form, options)
}

/// [`transform_rdf`] over a source of quads that can fail, such as a parser.
pub fn try_transform_rdf<Q: Borrow<Quad>, E: From<JsonLdError>>(
    quads: impl IntoIterator<Item = std::result::Result<Q, E>>,
    form: &Form,
    options: &Options,
) -> std::result::Result<Value, E> {
    try_transform_rdf_with(
        |push| {
            for quad in quads {
                push(quad?.borrow())?;
            }
            Ok(())
        },
        form,
        options,
    )
}

/// The push form of [`try_transform_rdf`] for scans and cursors that lend one quad at
/// a time. The producer must propagate errors from `push` and from the source.
pub fn try_transform_rdf_with<E: From<JsonLdError>>(
    produce: impl FnOnce(&mut dyn FnMut(&Quad) -> Result<()>) -> std::result::Result<(), E>,
    form: &Form,
    options: &Options,
) -> std::result::Result<Value, E> {
    let p = Processor::new(options);
    let mut reader = rdf::Reader::new(&p);
    produce(&mut |quad| reader.push(quad))?;
    let expanded = reader.finish()?;
    Ok(p.write_form(expanded, form)?)
}

/// A context that declares prefixes, to compact a document with. JSON-LD cannot declare an
/// empty prefix or a namespace that is no absolute IRI, so those are left out.
pub fn prefix_context<P: AsRef<str>, N: AsRef<str>>(
    prefixes: impl IntoIterator<Item = (P, N)>,
) -> Value {
    let mut terms = serde_json::Map::new();
    for (prefix, namespace) in prefixes {
        let (prefix, namespace) = (prefix.as_ref(), namespace.as_ref());
        if matches!(prefix, "" | "_")
            || prefix.starts_with('@')
            || prefix.contains([':', '/'])
            || oxiri::Iri::parse(namespace).is_err()
        {
            continue;
        }
        // a plain definition serves as a prefix only when the IRI ends in a delimiter
        let definition = if namespace.ends_with([':', '/', '?', '#', '[', ']', '@']) {
            Value::from(namespace)
        } else {
            serde_json::json!({"@id": namespace, "@prefix": true})
        };
        terms.insert(prefix.to_string(), definition);
    }
    Value::Object(terms)
}

impl Processor<'_> {
    fn expand_input(&self, input: &Value) -> Result<Vec<Value>> {
        let base = self.opts.base.as_deref();
        let mut context = self.initial_context()?;
        if let Some(initial) = &self.opts.expand_context {
            let initial = initial
                .as_object()
                .and_then(|m| m.get("@context"))
                .unwrap_or(initial);
            self.check_depth(initial)?;
            context = self.process_context(&context, initial, base, Scope::LOCAL)?;
        }
        self.expand_document(&context, input, base, false)
    }

    fn write_form(&self, expanded: Vec<Value>, form: &Form) -> Result<Value> {
        match form {
            Form::Expanded => Ok(Value::Array(expanded)),
            Form::Compacted(context) => self.compact_document(&expanded, context, false),
            Form::Flattened(context) => self.flatten_document(expanded, context.as_ref()),
            Form::Framed(frame) => self.frame_document(expanded, frame),
        }
    }

    fn flatten_document(&self, expanded: Vec<Value>, context: Option<&Value>) -> Result<Value> {
        let flattened = NodeMap::new(self, expanded)?.flatten(self)?;
        match context {
            Some(context) => self.compact_document(&flattened, context, true),
            None => Ok(Value::Array(flattened)),
        }
    }
}
