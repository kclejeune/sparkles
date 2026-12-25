//! Sparkles patch: the entities that a document type declares, and the budget that their
//! expansion is held to.
//!
//! An entity is expanded once, when it is declared, so its value holds no reference that
//! is expanded again. A short document can still describe a very large one, by entities
//! that repeat each other or by many references to one long entity. Every value is
//! therefore measured before it is expanded, and a document past a limit is refused
//! before the memory for the expansion is allocated:
//!
//! - a document declares at most [`MAX_ENTITIES`] entities,
//! - an entity expands to at most [`MAX_ENTITY_BYTES`],
//! - entities refer to each other at most [`MAX_ENTITY_DEPTH`] levels deep,
//! - the declared values and the expansions in the document take at most
//!   [`MAX_ENTITY_EXPANSION`] bytes together.
//!
//! The usual entities stand for namespaces and are short, but a large ontology refers to
//! them millions of times. An attribute value, a text or a name is therefore counted only
//! where its expansion passes [`FREE_VALUE_BYTES`] and [`FREE_GROWTH`] times what is
//! written, which keeps the uncounted part in proportion to the document. What is counted
//! does not depend on the order in which the values are read.

use crate::error::{RdfXmlParseError, RdfXmlSyntaxError};
use quick_xml::Error;
use quick_xml::escape::{resolve_xml_entity, unescape_with};
use std::collections::HashMap;
use std::str;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The most entities a document may declare.
pub const MAX_ENTITIES: usize = 1024;
/// The most bytes the value of one entity may take once it is expanded.
pub const MAX_ENTITY_BYTES: usize = 16 << 10;
/// The most levels that entities may refer to each other. An entity without references
/// is one level.
pub const MAX_ENTITY_DEPTH: usize = 8;
/// The most bytes that the declared values and the counted expansions of a document may
/// take together.
pub const MAX_ENTITY_EXPANSION: usize = 1 << 20;
/// An expanded value of this size or less is not counted.
const FREE_VALUE_BYTES: usize = 256;
/// An expanded value of at most this many times its written length is not counted.
const FREE_GROWTH: usize = 4;

struct Entity {
    value: String,
    depth: usize,
}

/// The entities a document type declares.
#[derive(Default)]
pub struct Entities {
    values: HashMap<String, Entity>,
    declarations: usize,
    /// the bytes of all declared values
    declared: usize,
}

impl Entities {
    pub fn resolve(&self, name: &str) -> Option<&str> {
        resolve_xml_entity(name).or_else(|| Some(self.values.get(name)?.value.as_str()))
    }

    /// Expands and keeps the entity `name`, whose declared value is `raw`.
    pub fn declare(&mut self, name: &str, raw: &str) -> Result<(), RdfXmlParseError> {
        if self.declarations >= MAX_ENTITIES {
            return Err(RdfXmlSyntaxError::msg(format!(
                "The document type declares more than {MAX_ENTITIES} entities"
            ))
            .into());
        }
        let (bytes, references) = self.measure(raw);
        if references >= MAX_ENTITY_DEPTH {
            return Err(RdfXmlSyntaxError::msg(format!(
                "Entities refer to each other more than {MAX_ENTITY_DEPTH} levels deep"
            ))
            .into());
        }
        if bytes > MAX_ENTITY_BYTES {
            return Err(RdfXmlSyntaxError::msg(format!(
                "An entity expands to more than {MAX_ENTITY_BYTES} bytes"
            ))
            .into());
        }
        if self.declared + bytes > MAX_ENTITY_EXPANSION {
            return Err(exceeded().into());
        }
        let value = unescape_with(raw, |e| self.resolve(e))
            .map_err(Error::from)?
            .into_owned();
        self.declarations += 1;
        self.declared += bytes;
        self.values.insert(
            name.to_owned(),
            Entity {
                value,
                depth: references + 1,
            },
        );
        Ok(())
    }

    /// Counts the expansion of `raw`, an attribute value, a text or a name, against the
    /// budget, of which `spent` bytes are used. It is called before `raw` is expanded.
    /// The parsers of one document's fragments share `spent`. Whatever order they count
    /// in, one of them is refused exactly when the whole document is over the budget.
    pub fn charge(&self, raw: &[u8], spent: &AtomicUsize) -> Result<(), RdfXmlSyntaxError> {
        if self.values.is_empty() {
            return Ok(());
        }
        let Ok(raw) = str::from_utf8(raw) else {
            return Ok(()); // the decoder refuses it
        };
        let free = raw.len().saturating_mul(FREE_GROWTH).max(FREE_VALUE_BYTES);
        let counted = self.measure(raw).0.saturating_sub(free);
        if counted == 0 {
            return Ok(());
        }
        // neither is added once the budget is passed, so the sum cannot overflow
        if counted > MAX_ENTITY_EXPANSION || spent.load(Ordering::Relaxed) > MAX_ENTITY_EXPANSION {
            return Err(exceeded());
        }
        let spent = spent.fetch_add(counted, Ordering::Relaxed) + counted;
        if self.declared + spent > MAX_ENTITY_EXPANSION {
            return Err(exceeded());
        }
        Ok(())
    }

    /// The most bytes that `raw` takes once its references are expanded, and the depth of
    /// the deepest entity it refers to.
    fn measure(&self, raw: &str) -> (usize, usize) {
        let mut bytes = raw.len();
        let mut depth = 0;
        let mut rest = raw;
        while let Some(start) = rest.find('&') {
            rest = &rest[start + 1..];
            let Some(end) = rest.find(';') else {
                break; // the expansion refuses it
            };
            let name = &rest[..end];
            if resolve_xml_entity(name).is_none() {
                if let Some(entity) = self.values.get(name) {
                    // the reference is `&`, the name and `;`
                    bytes = (bytes - (end + 2)).saturating_add(entity.value.len());
                    depth = depth.max(entity.depth);
                }
            }
            rest = &rest[end + 1..];
        }
        (bytes, depth)
    }
}

fn exceeded() -> RdfXmlSyntaxError {
    RdfXmlSyntaxError::msg(format!(
        "The entities of the document expand to more than {MAX_ENTITY_EXPANSION} bytes"
    ))
}
